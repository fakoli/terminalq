//! Local human identities. Only public names and principal IDs enter the room store.
pub(crate) mod access_requests;
pub(crate) mod mail;
mod owner_rename;
pub(crate) mod passkeys;
pub(crate) mod test_bed;
use crate::account_policy::{
    LoginThrottle, normalize_username, valid_display_name, valid_password,
};
use crate::auth::{AuthState, LOCAL_OWNER_PRINCIPAL_ID, Session, SessionPrincipal, random_token};
use crate::errors::ProblemDetails;
use crate::health::current_utc_timestamp;
use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteRow};
use sqlx::{ConnectOptions, Connection, FromRow, Row, SqliteConnection};
use std::path::Path;
use std::time::Instant;
use terminalq_domain::identity::PrincipalId;
use terminalq_store::preferences::PreferenceStore;
use tokio::sync::Mutex;

const DIRECTORY: &str = "/api/v1/accounts";
const LOGIN: &str = "/api/v1/session/login";
const CHANGE: &str = "/api/v1/session/password";
const UNAVAILABLE: &str =
    "Cannot open the local account directory. Check the private account files.";
const PASSWORD_GUIDE: &str =
    "Use 15 to 128 characters, including at least one non-space character.";

// This is the only account type that can be returned over HTTP.
#[derive(Serialize, FromRow)]
pub(crate) struct Account {
    principal_id: String,
    username: String,
    display_name: String,
    #[sqlx(skip)]
    role: &'static str,
    enabled: bool,
    must_change: bool,
    revision: i64,
}

impl Account {
    fn sign_in(self, auth: &AuthState) -> Result<crate::auth::EstablishedSession, ProblemDetails> {
        auth.sign_in(SessionPrincipal {
            principal_id: self.principal_id,
            display_name: self.display_name,
            role: self.role,
            kind: "human",
            owner_principal_id: None,
        })
        .map_err(unavailable)
    }

    fn read(row: &SqliteRow) -> Result<Self, sqlx::Error> {
        let mut account = Self::from_row(row)?;
        account.role = if account.principal_id == LOCAL_OWNER_PRINCIPAL_ID {
            "owner"
        } else {
            "member"
        };
        Ok(account)
    }
}

struct Directory {
    db: SqliteConnection,
    throttle: LoginThrottle,
    passkeys: passkeys::Ceremonies,
    mail: mail::Challenges,
}

/// An enrolled workspace has no launcher credentials or remote identity provider.
pub struct Accounts {
    // ponytail: serialize verification and session changes for one workspace. For larger
    // directories, use a bounded hash pool and recheck the revision at session issuance.
    directory: Mutex<Directory>,
    missing_account_hash: String,
    mailer: Option<mail::Mailer>,
    pub(crate) test_bed: Option<std::path::PathBuf>,
    pub(crate) request_site: Option<access_requests::RequestSite>,
    pub(crate) relying_party: Option<passkeys::RelyingParty>,
    pub(crate) preferences: PreferenceStore,
}

async fn connect(path: &Path) -> Result<SqliteConnection, &'static str> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .disable_statement_logging();
    SqliteConnection::connect_with(&options)
        .await
        .map_err(|_| UNAVAILABLE)
}

async fn hash_password(password: String) -> Result<String, &'static str> {
    if !valid_password(&password) {
        return Err(PASSWORD_GUIDE);
    }
    tokio::task::spawn_blocking(move || {
        let mut salt = [0u8; 16];
        getrandom::getrandom(&mut salt).map_err(|_| UNAVAILABLE)?;
        let salt = SaltString::encode_b64(&salt).map_err(|_| UNAVAILABLE)?;
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|hash| hash.to_string())
            .map_err(|_| UNAVAILABLE)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

async fn verify(password: String, phc: String) -> bool {
    tokio::task::spawn_blocking(move || {
        PasswordHash::new(&phc).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(password.as_bytes(), &hash)
                .is_ok()
        })
    })
    .await
    .unwrap_or(false)
}

fn valid_fields(username: &str, name: &str) -> Result<String, &'static str> {
    if !valid_display_name(name) {
        return Err("Enter a name of 1 to 80 characters without leading or trailing spaces.");
    }
    normalize_username(username)
        .filter(|_| username == username.trim())
        .ok_or("Use 3 to 32 letters, numbers, hyphens or underscores. Start with a letter.")
}

async fn provision_profile(
    preferences: &PreferenceStore,
    account: &Account,
) -> Result<(), &'static str> {
    let principal = PrincipalId::parse(&account.principal_id).map_err(|_| UNAVAILABLE)?;
    preferences
        .provision_owner_principal(&principal, &account.display_name, &current_utc_timestamp())
        .await
        .map_err(|_| UNAVAILABLE)
}

fn unavailable(_: impl std::fmt::Display) -> ProblemDetails {
    ProblemDetails::unavailable(DIRECTORY)
}

fn invalid(instance: &str, message: &str) -> ProblemDetails {
    ProblemDetails::validation_field(instance, "$body", "invalid_value", message)
}

async fn new_hash(value: String, path: &str) -> Result<String, ProblemDetails> {
    hash_password(value).await.map_err(|error| {
        if error == PASSWORD_GUIDE {
            invalid(path, PASSWORD_GUIDE)
        } else {
            unavailable(error)
        }
    })
}

async fn list(db: &mut SqliteConnection) -> Result<Vec<Account>, sqlx::Error> {
    sqlx::query("SELECT principal_id, username, display_name, enabled, must_change, revision FROM accounts ORDER BY username")
        .try_map(|row| Account::read(&row)).fetch_all(db).await
}

impl Accounts {
    /// Called only by local setup on a new, private, empty file under the workspace lock.
    pub async fn enroll(
        path: &Path,
        username: &str,
        name: &str,
        password: String,
    ) -> Result<(), &'static str> {
        let username = valid_fields(username, name)?;
        let hash = hash_password(password).await?;
        let mut db = connect(path).await?;
        let mut tx = db.begin().await.map_err(|_| UNAVAILABLE)?;
        sqlx::raw_sql(include_str!("accounts.sql"))
            .execute(&mut *tx)
            .await
            .map_err(|_| UNAVAILABLE)?;
        sqlx::query("INSERT INTO accounts(principal_id, username, display_name, password_phc) VALUES (?,?,?,?)")
            .bind(LOCAL_OWNER_PRINCIPAL_ID).bind(username).bind(name).bind(hash)
            .execute(&mut *tx).await.map_err(|_| UNAVAILABLE)?;
        tx.commit().await.map_err(|_| UNAVAILABLE)?;
        db.close().await.map_err(|_| UNAVAILABLE)
    }

    /// Reconcile public profiles on startup, including after a workspace restore.
    pub async fn open(path: &Path, preferences: PreferenceStore) -> Result<Self, &'static str> {
        let mut db = connect(path).await?;
        let accounts = list(&mut db).await.map_err(|_| UNAVAILABLE)?;
        if !accounts
            .iter()
            .any(|account| account.role == "owner" && account.enabled && !account.must_change)
        {
            return Err(UNAVAILABLE);
        }
        for account in accounts {
            provision_profile(&preferences, &account).await?;
        }
        let mut tx = db.begin().await.map_err(|_| UNAVAILABLE)?;
        sqlx::raw_sql(include_str!("account_security.sql"))
            .execute(&mut *tx)
            .await
            .map_err(|_| UNAVAILABLE)?;
        tx.commit().await.map_err(|_| UNAVAILABLE)?;
        Ok(Self {
            directory: Mutex::new(Directory {
                db,
                throttle: LoginThrottle::default(),
                passkeys: passkeys::Ceremonies::default(),
                mail: mail::Challenges::default(),
            }),
            mailer: None,
            test_bed: None,
            request_site: None,
            relying_party: None,
            missing_account_hash: hash_password(random_token(32).map_err(|_| UNAVAILABLE)?).await?,
            preferences,
        })
    }

    /// Bind passkeys to the configured site or the actual local listener. Synthetic
    /// startup never examines delivery configuration or opens a mail key file.
    pub fn with_browser_access(
        mut self,
        mode: crate::config::Mode,
        live_opt_in: bool,
        port: u16,
        origin: Option<&crate::policy_guard::AllowedOrigin>,
    ) -> Result<Self, &'static str> {
        self.relying_party = Some(passkeys::RelyingParty::new(origin, port));
        if mode == crate::config::Mode::Live && live_opt_in {
            self.mailer = mail::Mailer::from_env(origin)?;
            self.request_site =
                access_requests::RequestSite::from_env(origin, self.email_enabled())?;
        }
        Ok(self)
    }

    pub(crate) async fn can_invite(&self, room_id: &str, id: &str) -> Result<bool, ProblemDetails> {
        // The finance desk uses personal snapshots. Only general chat rooms are shareable.
        let general: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_settings WHERE room_id=? AND profile='general')",
        )
        .bind(room_id)
        .fetch_one(self.preferences.pool())
        .await
        .map_err(unavailable)?;
        if !general {
            return Ok(false);
        }
        let mut directory = self.directory.lock().await;
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE principal_id = ? AND principal_id <> ? AND enabled)")
            .bind(id).bind(LOCAL_OWNER_PRINCIPAL_ID).fetch_one(&mut directory.db).await.map_err(unavailable)
    }

    pub(crate) async fn list(&self) -> Result<Vec<Account>, ProblemDetails> {
        list(&mut self.directory.lock().await.db)
            .await
            .map_err(unavailable)
    }

    pub(crate) async fn create(
        &self,
        username: &str,
        name: &str,
        password: String,
    ) -> Result<Account, ProblemDetails> {
        self.create_member(username, name, password, None).await
    }

    async fn create_member(
        &self,
        username: &str,
        name: &str,
        password: String,
        setup_email: Option<&str>,
    ) -> Result<Account, ProblemDetails> {
        let username =
            valid_fields(username, name).map_err(|message| invalid(DIRECTORY, message))?;
        let mut directory = self.directory.lock().await;
        let hash = new_hash(password, DIRECTORY).await?;
        let mut tx = directory.db.begin().await.map_err(unavailable)?;
        let account = self
            .insert_member(&mut tx, &username, name, hash, setup_email, DIRECTORY)
            .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(account)
    }

    // A request approval consumes its pending row in this same transaction.
    async fn insert_member(
        &self,
        db: &mut SqliteConnection,
        username: &str,
        name: &str,
        hash: String,
        setup_email: Option<&str>,
        instance: &str,
    ) -> Result<Account, ProblemDetails> {
        let failed = || ProblemDetails::unavailable(instance);
        let id = format!("prn_user_{}", random_token(16).map_err(|_| failed())?);
        let row = sqlx::query("INSERT INTO accounts(principal_id,username,display_name,password_phc,must_change)
            VALUES (?,?,?,?,1) RETURNING principal_id,username,display_name,enabled,must_change,revision")
            .bind(id).bind(username).bind(name).bind(hash).fetch_one(&mut *db).await
            .map_err(|err| match &err {
                sqlx::Error::Database(error) if error.is_unique_violation() || error.is_check_violation()
                    || error.message().contains("already exists") => invalid(instance, "Choose a different username."),
                _ => failed(),
            })?;
        let account = Account::read(&row).map_err(|_| failed())?;
        if let Some(address) = setup_email {
            sqlx::query(
                "INSERT INTO account_email(principal_id, address, verified) VALUES (?, ?, 0)",
            )
            .bind(&account.principal_id)
            .bind(address)
            .execute(&mut *db)
            .await
            .map_err(|_| failed())?;
        }
        provision_profile(&self.preferences, &account)
            .await
            .map_err(|_| failed())?;
        Ok(account)
    }

    pub(crate) async fn update(
        &self,
        auth: &AuthState,
        id: &str,
        revision: i64,
        enabled: Option<bool>,
        password: Option<String>,
    ) -> Result<Account, ProblemDetails> {
        if id == LOCAL_OWNER_PRINCIPAL_ID || revision < 1 || enabled.is_some() == password.is_some()
        {
            return Err(invalid(
                DIRECTORY,
                "Select one change for a member account.",
            ));
        }
        let mut directory = self.directory.lock().await;
        let hash = match password {
            Some(value) => Some(new_hash(value, DIRECTORY).await?),
            None => None,
        };
        let mut tx = directory.db.begin().await.map_err(unavailable)?;
        let row = sqlx::query("UPDATE accounts SET enabled=COALESCE(?,enabled),password_phc=COALESCE(?,password_phc),
            must_change=CASE WHEN ? THEN 1 ELSE must_change END,revision=revision+1
            WHERE principal_id=? AND revision=? RETURNING principal_id,username,display_name,enabled,must_change,revision")
            .bind(enabled).bind(&hash).bind(hash.is_some()).bind(id).bind(revision)
            .fetch_optional(&mut *tx).await.map_err(unavailable)?
            .ok_or_else(|| ProblemDetails::stale_revision_conflict(DIRECTORY))?;
        let account = Account::read(&row).map_err(unavailable)?;
        auth.revoke_sessions(id, None).map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        directory.forget_pending(id);
        Ok(account)
    }

    pub(crate) async fn login(
        &self,
        auth: &AuthState,
        username: &str,
        password: String,
        replacement: Option<String>,
    ) -> Result<Option<crate::auth::EstablishedSession>, ProblemDetails> {
        let denied = || ProblemDetails::unauthorized(LOGIN);
        let username = normalize_username(username)
            .filter(|_| username.chars().count() <= 128)
            .ok_or_else(denied)?;
        let mut directory = self.directory.lock().await;
        if !directory.throttle.allow(&username, Instant::now()) || !valid_password(&password) {
            return Err(denied());
        }
        let row = sqlx::query("SELECT * FROM accounts WHERE username=? AND enabled")
            .bind(username)
            .fetch_optional(&mut directory.db)
            .await
            .map_err(unavailable)?;
        let hash = match &row {
            Some(row) => row.try_get("password_phc").map_err(unavailable)?,
            None => self.missing_account_hash.clone(),
        };
        let reused = replacement.as_ref() == Some(&password);
        if !verify(password, hash).await {
            return Err(denied());
        }
        let account = Account::read(&row.ok_or_else(denied)?).map_err(unavailable)?;
        if account.must_change {
            let Some(next) = replacement else {
                return Ok(None);
            };
            if reused {
                return Err(invalid(
                    LOGIN,
                    "Choose a value different from the temporary one.",
                ));
            }
            directory
                .replace_password(auth, &account.principal_id, new_hash(next, LOGIN).await?)
                .await?;
        } else if replacement.is_some() {
            return Err(invalid(
                LOGIN,
                "Sign in first, then make this change in My account.",
            ));
        }
        account.sign_in(auth).map(Some)
    }

    pub(crate) async fn change_password(
        &self,
        auth: &AuthState,
        session: &Session,
        password: String,
        next: String,
    ) -> Result<(), ProblemDetails> {
        let id = &session.principal.principal_id;
        let mut directory = self.directory.lock().await;
        if password == next {
            return Err(invalid(
                CHANGE,
                "Choose a value different from the current one.",
            ));
        }
        directory
            .confirm_password(auth, session, password, CHANGE)
            .await?;
        directory
            .replace_password(auth, id, new_hash(next, CHANGE).await?)
            .await
    }
}

impl Directory {
    fn forget_pending(&mut self, principal: &str) {
        self.mail.forget(principal);
        self.passkeys.cancel_registration(principal);
    }

    async fn confirm_password(
        &mut self,
        auth: &AuthState,
        session: &Session,
        password: String,
        instance: &str,
    ) -> Result<Account, ProblemDetails> {
        let row = sqlx::query(
            "SELECT * FROM accounts WHERE principal_id=? AND enabled AND NOT must_change",
        )
        .bind(&session.principal.principal_id)
        .fetch_optional(&mut self.db)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| ProblemDetails::unauthorized(instance))?;
        let account = Account::read(&row).map_err(unavailable)?;
        let hash = row.try_get("password_phc").map_err(unavailable)?;
        if !self.throttle.allow(&account.username, Instant::now())
            || !valid_password(&password)
            || !verify(password, hash).await
        {
            return Err(invalid(
                instance,
                "Check your current entry or try again in a minute.",
            ));
        }
        if !auth.session_active(session) {
            return Err(ProblemDetails::unauthorized(instance));
        }
        Ok(account)
    }

    async fn replace_password(
        &mut self,
        auth: &AuthState,
        id: &str,
        hash: String,
    ) -> Result<(), ProblemDetails> {
        auth.revoke_sessions(id, None).map_err(unavailable)?;
        sqlx::query("UPDATE accounts SET password_phc=?,must_change=0,revision=revision+1 WHERE principal_id=?")
            .bind(hash).bind(id).execute(&mut self.db).await.map_err(unavailable)?;
        self.forget_pending(id);
        Ok(())
    }
}
