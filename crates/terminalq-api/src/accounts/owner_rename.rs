//! The local, offline transition from one owner login to another.

use super::*;
use crate::config::AppConfig;

// A maintenance operation must not run setup or adopt a partial directory.
// Check the private files without tightening permissions or creating markers.
fn require_private(path: &Path, directory: bool, optional: bool) -> Result<(), &'static str> {
    let metadata = match std::fs::symlink_metadata(path) {
        Err(e) if optional && e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result.map_err(|_| UNAVAILABLE)?,
    };
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(UNAVAILABLE);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let expected = if directory { 0o700 } else { 0o600 };
        if metadata.mode() & 0o777 != expected || (!directory && metadata.nlink() != 1) {
            return Err(UNAVAILABLE);
        }
    }
    Ok(())
}

fn owner_directory(config: &AppConfig) -> Result<std::path::PathBuf, &'static str> {
    let root = config.active_root();
    if !config.modes_are_isolated() {
        return Err(UNAVAILABLE);
    }
    require_private(&config.home, true, false)?;
    require_private(root, true, false)?;
    let record = config
        .home
        .join(format!("{}.accounts-required", config.mode.as_str()));
    require_private(&record, false, false)?;
    require_private(&root.join("accounts.enabled"), false, false)?;
    let path = root.join("accounts.sqlite3");
    require_private(&path, false, false)?;
    for suffix in ["-journal", "-wal", "-shm"] {
        require_private(&root.join(format!("accounts.sqlite3{suffix}")), false, true)?;
    }
    Ok(path)
}

impl Accounts {
    /// Change the sole owner's login in an enrolled, stopped workspace.
    /// The CLI first checks the layout of both modes. Check enrollment under lock.
    /// Startup reconciles the public name using the unchanged principal ID.
    pub async fn rename_owner(
        config: &AppConfig,
        current_username: &str,
        next_username: &str,
        display_name: &str,
        password: String,
    ) -> Result<(), &'static str> {
        const DENIED: &str = "Check the current owner's sign-in details.";
        const TAKEN: &str = "That username is in use or retired. Choose another username.";
        let current = normalize_username(current_username).ok_or(DENIED)?;
        // Rust's trim excludes the byte order mark. The browser trims it
        // and rejects the entire account list if a name becomes blank.
        if display_name.trim_matches('\u{feff}') != display_name {
            return Err("Remove leading or trailing spaces from the display name.");
        }
        let next = valid_fields(next_username, display_name)?;
        if next == current {
            return Err("Choose a different username.");
        }
        owner_directory(config)?;
        let _ownership = terminalq_store::startup::acquire_local_ownership(&config.store_path())
            .map_err(
                |_| "Stop the workspace and check its private store before renaming the owner.",
            )?;
        let mut db = connect(&owner_directory(config)?).await?;
        let mut tx = db
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| UNAVAILABLE)?;
        let (hash, revision): (String, i64) = sqlx::query_as(
            "SELECT password_phc,revision FROM accounts
             WHERE principal_id=? AND username=? AND enabled AND NOT must_change",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .bind(&current)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| UNAVAILABLE)?
        .ok_or(DENIED)?;
        if !valid_password(&password) || !verify(password, hash).await {
            return Err(DENIED);
        }

        let migrated: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                WHERE type='table' AND name='owner_login_changes')",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| UNAVAILABLE)?;
        if !migrated {
            sqlx::raw_sql(include_str!("owner_rename.sql"))
                .execute(&mut *tx)
                .await
                .map_err(|_| UNAVAILABLE)?;
        }
        let guards: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND tbl_name='accounts'
             AND name IN ('accounts_insert_conflict_guard', 'accounts_owner_insert_guard',
               'accounts_identity_immutable', 'accounts_revision_advance_once',
               'accounts_owner_update_guard', 'accounts_owner_delete_guard', 'reserve_former_owner_names')",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| UNAVAILABLE)?;
        if guards != 7 {
            return Err(UNAVAILABLE);
        }
        let in_use: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE username=?)
                 OR EXISTS(SELECT 1 FROM owner_login_changes WHERE previous_username=?)",
        )
        .bind(&next)
        .bind(&next)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| UNAVAILABLE)?;
        if in_use {
            return Err(TAKEN);
        }
        sqlx::query(
            "INSERT INTO owner_login_changes(previous_username,next_username,previous_revision)
             VALUES (?,?,?)",
        )
        .bind(&current)
        .bind(&next)
        .bind(revision)
        .execute(&mut *tx)
        .await
        .map_err(|_| UNAVAILABLE)?;
        let updated = sqlx::query(
            "UPDATE accounts SET username=?,display_name=?,revision=revision+1
             WHERE principal_id=? AND username=? AND revision=?",
        )
        .bind(&next)
        .bind(display_name)
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .bind(&current)
        .bind(revision)
        .execute(&mut *tx)
        .await
        .map_err(|_| UNAVAILABLE)?;
        if updated.rows_affected() != 1 {
            return Err(UNAVAILABLE);
        }
        tx.commit().await.map_err(|_| UNAVAILABLE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Mode;
    use terminalq_store::startup;

    struct Workspace {
        _home: tempfile::TempDir,
        config: AppConfig,
        password: String,
    }

    impl Workspace {
        async fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let config = AppConfig::new(home.path(), Mode::Synthetic);
            std::fs::create_dir(config.active_root()).unwrap();
            let path = config.active_root().join("accounts.sqlite3");
            for file in [
                &path,
                &config.active_root().join("accounts.enabled"),
                &config.home.join("synthetic.accounts-required"),
            ] {
                std::fs::File::create_new(file).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for dir in [&config.home, config.active_root()] {
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
                }
            }
            let password = random_token(24).unwrap();
            Accounts::enroll(&path, "founder", "Original", password.clone())
                .await
                .unwrap();
            Self {
                _home: home,
                config,
                password,
            }
        }

        async fn directory(&self) -> SqliteConnection {
            connect(&self.config.active_root().join("accounts.sqlite3"))
                .await
                .unwrap()
        }

        async fn rename(&self, current: &str, next: &str, name: &str) -> Result<(), &'static str> {
            Accounts::rename_owner(&self.config, current, next, name, self.password.clone()).await
        }
    }

    #[tokio::test]
    async fn same_identity_survives_reopen_and_previous_logins_stay_reserved() {
        let w = Workspace::new().await;
        let pool = startup::open_local(&w.config.store_path(), true)
            .await
            .unwrap();
        let preferences = PreferenceStore::new(pool.clone());
        let path = w.config.active_root().join("accounts.sqlite3");
        let accounts = Accounts::open(&path, preferences.clone()).await.unwrap();
        let member = accounts
            .create("reader", "Reader", random_token(24).unwrap())
            .await
            .unwrap();
        drop(accounts);
        let mut db = w.directory().await;
        sqlx::query("INSERT INTO account_email VALUES (?, 'owner@example.test', 1)")
            .bind(LOCAL_OWNER_PRINCIPAL_ID)
            .execute(&mut db)
            .await
            .unwrap();
        let rooms = |pool| async move {
            sqlx::query_as::<_, (String, String, String)>(
                "SELECT room_id,principal_id,role FROM room_members ORDER BY room_id,principal_id",
            )
            .fetch_all(pool)
            .await
            .unwrap()
        };
        let memberships = rooms(&pool).await;
        assert!(!memberships.is_empty());
        w.rename("Founder", "New_Login", "Renée").await.unwrap();

        let reopened = Accounts::open(&path, preferences).await.unwrap();
        let auth = AuthState::disabled(Mode::Synthetic);
        let owner = reopened
            .login(&auth, "new_login", w.password.clone(), None)
            .await
            .unwrap()
            .unwrap()
            .session
            .principal;
        assert_eq!(owner.principal_id, LOCAL_OWNER_PRINCIPAL_ID);
        assert_eq!(owner.role, "owner");
        assert_eq!(owner.display_name, "Renée");
        assert_eq!(memberships, rooms(&pool).await);
        let name: String = sqlx::query_scalar("SELECT display_name FROM principals WHERE id=?")
            .bind(LOCAL_OWNER_PRINCIPAL_ID)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(name, owner.display_name);
        assert!(
            reopened
                .login(&auth, "founder", w.password.clone(), None)
                .await
                .is_err()
        );
        assert!(
            reopened
                .create("founder", "Another", random_token(24).unwrap())
                .await
                .is_err()
        );
        let people = reopened.list().await.unwrap();
        assert_eq!(people.len(), 2);
        assert!(people.iter().any(|p| p.username == "reader"
            && p.principal_id == member.principal_id
            && p.revision == member.revision));
        assert!(
            people
                .iter()
                .any(|p| p.username == "new_login" && p.role == "owner" && p.revision == 2)
        );
        let verified: bool = sqlx::query_scalar(
            "SELECT verified FROM account_email
             WHERE principal_id=? AND address='owner@example.test'",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert!(verified);
        drop(reopened);
        w.rename("new_login", "another", "New Name").await.unwrap();
        assert!(w.rename("another", "founder", "Previous").await.is_err());
        for user in ["reader", "another"] {
            assert!(
                sqlx::query(
                    "UPDATE accounts SET username='unapproved',revision=revision+1 WHERE username=?"
                )
                .bind(user)
                .execute(&mut db)
                .await
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn refuses_running_workspace_invalid_identity_bad_password_and_collisions() {
        let w = Workspace::new().await;
        let guard = startup::acquire_local_ownership(&w.config.store_path()).unwrap();
        assert!(w.rename("founder", "newname", "Name").await.is_err());
        drop(guard);
        let mut db = w.directory().await;
        sqlx::query(
            "INSERT INTO accounts(principal_id,username,display_name,password_phc,enabled)
             VALUES ('prn_user_12345678123456781234567812345678','reader','Reader',?,0)",
        )
        .bind(hash_password(random_token(24).unwrap()).await.unwrap())
        .execute(&mut db)
        .await
        .unwrap();
        let denied = Accounts::rename_owner(
            &w.config,
            "founder",
            "changed",
            "Name",
            random_token(24).unwrap(),
        )
        .await
        .unwrap_err();
        assert_eq!(
            terminalq_domain::policy::redact_diagnostic_text(denied),
            "Check the current owner's sign-in details."
        );
        for (current, next, name) in [
            ("reader", "changed", "Name"),
            ("founder", "bad name", "Name"),
            ("founder", "reader", "Name"),
            ("founder", "founder", "Other"),
            ("founder", "changed", " Name"),
            ("founder", "changed", ""),
        ] {
            assert!(w.rename(current, next, name).await.is_err());
        }
        let records = list(&mut db).await.unwrap();
        assert_eq!(records.len(), 2);
        assert!(records.iter().any(|p| p.username == "founder"
            && p.display_name == "Original"
            && p.revision == 1
            && p.enabled));
        assert!(records.iter().any(|p| p.username == "reader" && !p.enabled));
        w.rename("founder", "changed", "Name").await.unwrap();
    }

    #[tokio::test]
    async fn browser_whitespace_never_retires_the_current_login() {
        let w = Workspace::new().await;
        for name in [
            "\u{feff}",
            "\u{feff} \u{feff}",
            "\u{feff}Name",
            "Name\u{feff}",
        ] {
            assert!(w.rename("founder", "changed", name).await.is_err());
        }
        let mut db = w.directory().await;
        let owner = list(&mut db).await.unwrap().remove(0);
        assert_eq!(
            (
                owner.username.as_str(),
                owner.display_name.as_str(),
                owner.revision
            ),
            ("founder", "Original", 1)
        );
        w.rename("founder", "changed", "Zoë").await.unwrap();
    }

    #[tokio::test]
    async fn incomplete_enrollment_cannot_be_repaired_by_a_rename() {
        let w = Workspace::new().await;
        let record = w.config.home.join("synthetic.accounts-required");
        std::fs::remove_file(&record).unwrap();
        assert!(w.rename("founder", "new_login", "Name").await.is_err());
        assert!(!record.exists());
        assert_eq!(list(&mut w.directory().await).await.unwrap()[0].revision, 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn private_directory_and_enrollment_files_must_not_be_aliased() {
        let w = Workspace::new().await;
        let root = w.config.active_root();
        let alias = root.join("alias");
        for file in [
            root.join("accounts.sqlite3"),
            root.join("accounts.enabled"),
            w.config.home.join("synthetic.accounts-required"),
        ] {
            std::fs::hard_link(&file, &alias).unwrap();
            assert!(w.rename("founder", "new_login", "Name").await.is_err());
            std::fs::remove_file(&alias).unwrap();
        }
        let sidecar = root.join("accounts.sqlite3-wal");
        std::os::unix::fs::symlink(&alias, &sidecar).unwrap();
        assert!(w.rename("founder", "new_login", "Name").await.is_err());
        assert!(!alias.exists());
        std::fs::remove_file(&sidecar).unwrap();
        w.rename("founder", "new_login", "Name").await.unwrap();
    }

    #[tokio::test]
    async fn a_partial_migration_cannot_retire_another_login() {
        let w = Workspace::new().await;
        w.rename("founder", "second", "Name").await.unwrap();
        let mut db = w.directory().await;
        sqlx::query("DROP TRIGGER reserve_former_owner_names")
            .execute(&mut db)
            .await
            .unwrap();
        assert!(w.rename("second", "third", "Name").await.is_err());
        assert_eq!(list(&mut db).await.unwrap()[0].username, "second");
    }

    #[tokio::test]
    async fn failed_owner_write_rolls_back_the_retirement_and_preserves_the_original_guard() {
        let w = Workspace::new().await;
        let mut db = w.directory().await;
        sqlx::query(
            "CREATE TRIGGER interrupt_rename BEFORE UPDATE ON accounts
             BEGIN SELECT RAISE(ABORT,'interrupted'); END",
        )
        .execute(&mut db)
        .await
        .unwrap();
        assert!(w.rename("founder", "new_login", "Name").await.is_err());
        sqlx::query("DROP TRIGGER interrupt_rename")
            .execute(&mut db)
            .await
            .unwrap();
        assert!(
            sqlx::query("UPDATE accounts SET username='other',revision=revision+1")
                .execute(&mut db)
                .await
                .is_err()
        );
        assert_eq!(list(&mut db).await.unwrap()[0].revision, 1);
        w.rename("founder", "new_login", "Name").await.unwrap();
    }
}
