//! Offline story builder for a managed installation. Input is a disposable
//! SQLite copy, never a workspace home. The operator publishes only on success.
#[path = "test_bed/stories.rs"]
mod stories;

use super::AdminError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use stories::{STORIES, Story};
use terminalq_api::health::current_utc_timestamp;
use terminalq_api::live_starter_seed::SCRIPTED_DEMO_PRESET;
use terminalq_domain::addressing::ContributionId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomKind, RoomReplyPolicy};
use terminalq_store::messages::{
    BotContributionKind, ContributionStance, MessageStore, PersistBotMessageCommand,
};
use terminalq_store::room_lifecycle::{CreateRoomCommand, RoomLifecycleStore, RoomProfile};
use terminalq_store::startup::{SEED_OWNER_PRINCIPAL_ID, acquire_local_ownership, open_local};

const PURPOSE: &str = "Scripted demo with fictional figures. No live quotes or orders. This private room expires in 24 hours.";
const MANIFEST: &str = "demo-rooms.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Catalog,
    Stage {
        clean: bool,
        selection: String,
        directory: PathBuf,
    },
}

pub(super) fn parse(args: &[String]) -> Result<Command, AdminError> {
    match args {
        [action] if action == "catalog" => Ok(Command::Catalog),
        [action, selection, flag, directory]
            if matches!(action.as_str(), "load" | "clean")
                && (selection == "all" || STORIES.iter().any(|story| selection == story.key))
                && flag == "--stage"
                && Path::new(directory).is_absolute() =>
        {
            Ok(Command::Stage {
                clean: action == "clean",
                selection: selection.clone(),
                directory: directory.into(),
            })
        }
        _ => Err(AdminError::usage(
            "invalid_demo_options",
            "Use tq admin demo catalog or select load or clean, a listed story, and --stage with an absolute private staging directory.",
        )),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    room_id: String,
    creation_key: String,
    revision: i64,
    last_sequence: i64,
    messages: Vec<String>,
}
type Registry = BTreeMap<String, Registration>;

fn invalid<T>(_: T) -> AdminError {
    AdminError::runtime(
        "demo_stage_failed",
        "Cannot verify the private demo copy. Discard the stage and start from a fresh offline desk copy.",
    )
}

fn protected() -> AdminError {
    AdminError::runtime(
        "demo_changed",
        "A demo room has changed. Keep it and select an untouched room instead.",
    )
}

#[cfg(unix)]
fn read_stage(directory: &Path) -> Result<Registry, AdminError> {
    use std::os::unix::fs::MetadataExt;
    let root = directory.symlink_metadata().map_err(invalid)?;
    if !root.is_dir()
        || root.mode() & 0o077 != 0
        || fs::canonicalize(directory).map_err(invalid)? != directory
    {
        return Err(invalid(()));
    }
    let mut registry = Registry::new();
    let mut found = false;
    for entry in fs::read_dir(directory).map_err(invalid)? {
        let path = entry.map_err(invalid)?.path();
        let file = path.symlink_metadata().map_err(invalid)?;
        if !file.is_file()
            || file.uid() != root.uid()
            || file.mode() & 0o077 != 0
            || file.nlink() != 1
        {
            return Err(invalid(()));
        }
        match path.file_name().and_then(|n| n.to_str()) {
            Some("desk.sqlite3") if file.len() > 0 => found = true,
            Some(MANIFEST) if file.len() <= 8192 => {
                registry =
                    serde_json::from_slice(&fs::read(path).map_err(invalid)?).map_err(invalid)?;
                if registry
                    .keys()
                    .any(|key| !STORIES.iter().any(|story| key == story.key))
                {
                    return Err(invalid(()));
                }
            }
            _ => return Err(invalid(())),
        }
    }
    if !found {
        return Err(invalid(()));
    }
    Ok(registry)
}

#[cfg(not(unix))]
fn read_stage(_directory: &Path) -> Result<Registry, AdminError> {
    Err(invalid(()))
}

pub(super) async fn run(command: &Command) -> Result<Value, AdminError> {
    let Command::Stage {
        clean,
        selection,
        directory,
    } = command
    else {
        return Ok(Value::Array(STORIES.iter().map(|story| json!({
            "id":story.key, "title":story.title, "question":story.question, "show":story.show,
            "messages":4, "hours":24,
        })).collect()));
    };
    let mut registry = read_stage(directory)?;
    let path = directory.join("desk.sqlite3");
    let _ownership = acquire_local_ownership(&path).map_err(invalid)?;
    let pool = open_local(&path, false).await.map_err(invalid)?;
    let result = prepare(&pool, &mut registry, *clean, selection).await;
    // Only the main file travels from the stage to the stopped test installation.
    let checkpoint: Result<(i64, i64, i64), _> = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_one(&pool)
        .await;
    pool.close().await;
    let changed = result?;
    let (busy, frames, written) = checkpoint.map_err(invalid)?;
    if busy != 0 || frames < 0 || frames != written {
        return Err(invalid(()));
    }
    // Publishing just the database must not leave any pending WAL data behind.
    match directory.join("desk.sqlite3-wal").symlink_metadata() {
        Ok(file) if file.is_file() && file.len() == 0 => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(invalid(())),
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let next = directory.join("demo-next.json");
    let mut file = options.open(&next).map_err(invalid)?;
    file.write_all(&serde_json::to_vec(&registry).map_err(invalid)?)
        .map_err(invalid)?;
    file.sync_all().map_err(invalid)?;
    fs::rename(next, directory.join(MANIFEST)).map_err(invalid)?;
    Ok(json!({"changed":changed}))
}

// A registry and its store travel together. A missing entry must never make
// an existing story look available or cause cleanup to skip an active room.
async fn check_registry(pool: &SqlitePool, registry: &mut Registry) -> Result<(), AdminError> {
    let mut active: Vec<String> = sqlx::query_scalar(
        "SELECT room_id FROM room_settings AS r WHERE r.preset_id=?
         AND NOT EXISTS(SELECT 1 FROM room_tombstones WHERE room_id=r.room_id AND purged_at IS NOT NULL)",
    ).bind(SCRIPTED_DEMO_PRESET).fetch_all(pool).await.map_err(invalid)?;
    let mut expired = Vec::new();
    for (story, entry) in registry.iter() {
        if let Some(index) = active.iter().position(|room| room == &entry.room_id) {
            active.swap_remove(index);
            let created: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM idempotency_records WHERE room_id=? AND principal_id=?
                   AND operation='roomsCreate' AND idempotency_key=?)",
            )
            .bind(&entry.room_id)
            .bind(SEED_OWNER_PRINCIPAL_ID)
            .bind(&entry.creation_key)
            .fetch_one(pool)
            .await
            .map_err(invalid)?;
            if !created || !entry.creation_key.starts_with(&format!("demo.{story}.")) {
                return Err(invalid(()));
            }
        } else {
            let purged: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM room_tombstones WHERE room_id=? AND purged_at IS NOT NULL)"
            ).bind(&entry.room_id).fetch_one(pool).await.map_err(invalid)?;
            if !purged {
                return Err(invalid(()));
            }
            expired.push(story.clone());
        }
    }
    if !active.is_empty() {
        return Err(invalid(()));
    }
    for story in expired {
        registry.remove(&story);
    }
    Ok(())
}

async fn prepare(
    pool: &SqlitePool,
    registry: &mut Registry,
    clean: bool,
    selection: &str,
) -> Result<Vec<&'static str>, AdminError> {
    check_registry(pool, registry).await?;
    let mut changed = Vec::new();
    let now = current_utc_timestamp();
    let selected = STORIES
        .iter()
        .filter(|story| selection == "all" || story.key == selection);
    if clean {
        // A protected story blocks the whole selection, regardless of order.
        let mut rooms = Vec::new();
        for story in selected {
            if let Some(saved) = registry.get(story.key) {
                rooms.push((story.key, verify_cleanup(pool, story, saved).await?));
            }
        }
        for (key, id) in rooms {
            clean_story(pool, &id, &now).await?;
            registry.remove(key);
            changed.push(key);
        }
    } else {
        for story in selected {
            if !registry.contains_key(story.key) {
                let record = load_story(pool, story, &now).await?;
                registry.insert(story.key.to_owned(), record);
                changed.push(story.key);
            }
        }
    }
    Ok(changed)
}

fn speaker(name: &str) -> Result<PrincipalId, AdminError> {
    PrincipalId::parse(format!("prn_{name}_bot")).map_err(invalid)
}

async fn load_story(
    pool: &SqlitePool,
    story: &Story,
    now: &str,
) -> Result<Registration, AdminError> {
    let nonce: String = sqlx::query_scalar("SELECT lower(hex(randomblob(16)))")
        .fetch_one(pool)
        .await
        .map_err(invalid)?;
    let creation_key = format!("demo.{}.{}", story.key, nonce);
    let roster = vec![
        speaker("atlas")?,
        speaker(story.lead)?,
        speaker(story.skeptic)?,
    ];
    let room = RoomLifecycleStore::new(pool.clone())
        .create_room(CreateRoomCommand {
            actor_principal_id: PrincipalId::parse(SEED_OWNER_PRINCIPAL_ID).map_err(invalid)?,
            title: story.title.to_owned(),
            purpose: Some(PURPOSE.to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: Some(SCRIPTED_DEMO_PRESET.to_owned()),
            initial_bot_principal_ids: roster,
            reply_policy: Some(RoomReplyPolicy::explicit_only(false, false)),
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: IdempotencyKey::parse(&creation_key).map_err(invalid)?,
            now: now.to_owned(),
        })
        .await
        .map_err(invalid)?
        .room;
    let room_id = RoomId::parse(&room.room_id).map_err(invalid)?;
    let store = MessageStore::new(pool.clone());
    let mut messages: Vec<ContributionId> = Vec::new();
    use ContributionStance::{Challenges, Neutral, Supports};
    for (bot, label, text, stance) in [
        ("atlas", "Fictional scenario", story.question, Some(Neutral)),
        (story.lead, "First read", story.observation, Some(Supports)),
        (
            story.skeptic,
            "Second look",
            story.challenge,
            Some(Challenges),
        ),
        ("atlas", "Desk brief", story.synthesis, None),
    ] {
        let summary = stance.is_none();
        let dissent = stance == Some(Challenges);
        let message = store
            .persist_bot_message(PersistBotMessageCommand {
                room_id: room_id.clone(),
                bot_principal_id: speaker(bot)?,
                kind: if summary {
                    BotContributionKind::Synthesis
                } else {
                    BotContributionKind::Dispatch
                },
                title: format!("Demo · {label}"),
                // Room chat renders a distinct summary above the body. These
                // short scripted notes only need the body and labeled headline.
                summary: String::new(),
                body: text.to_owned(),
                stance,
                dissent,
                evidence_ids: vec![],
                linked_contribution_ids: if summary {
                    messages[1..].to_vec()
                } else {
                    Vec::new()
                },
                latency_ms: None,
                latency_display: None,
                query: None,
                parent_contribution_id: if dissent {
                    messages.last().cloned()
                } else {
                    None
                },
                turn_id: None,
                bot_run_id: None,
                handoff_id: None,
                now: now.to_owned(),
            })
            .await
            .map_err(invalid)?;
        messages.push(ContributionId::parse(message.contribution_id).map_err(invalid)?);
    }
    // Persisting an attributed post requires a contributing member. Once the
    // scripted posts exist, the three authors only read this room. In
    // particular, addressing them must not even queue a dispatch on restart.
    let frozen = sqlx::query(
        r#"UPDATE room_member_details SET room_role='viewer',
             requested_capabilities_json='["room.read"]',effective_permissions_json='["room.read"]'
           WHERE room_id=? AND room_role='member' AND status='active'
             AND principal_id IN (SELECT principal_id FROM bots WHERE operator_principal_id=?)"#,
    )
    .bind(room_id.as_str())
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .execute(pool)
    .await
    .map_err(invalid)?;
    if frozen.rows_affected() != 3 {
        return Err(invalid(()));
    }
    let (revision, last_sequence) = sqlx::query_as(
        "SELECT revision,last_event_sequence FROM room_mutation_heads WHERE room_id=?",
    )
    .bind(&room.room_id)
    .fetch_one(pool)
    .await
    .map_err(invalid)?;
    Ok(Registration {
        room_id: room.room_id,
        creation_key,
        revision,
        last_sequence,
        messages: messages.iter().map(|id| id.as_str().to_owned()).collect(),
    })
}

// Work only on the disposable copy. Even a title match, by itself, is never
// authority to remove a room. Reading the room does not prevent cleanup.
async fn verify_cleanup(
    pool: &SqlitePool,
    story: &Story,
    saved: &Registration,
) -> Result<RoomId, AdminError> {
    let id = RoomId::parse(&saved.room_id).map_err(invalid)?;
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT contribution_id FROM room_messages WHERE room_id=? ORDER BY message_order",
    )
    .bind(id.as_str())
    .fetch_all(pool)
    .await
    .map_err(invalid)?;
    if rows.len() != 4 || rows != saved.messages {
        return Err(protected());
    }
    let eligible: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM room_settings
         WHERE room_id=? AND room_kind='temporary' AND room_status='active'
           AND preset_id=? AND purpose=? AND policy_revision=0 AND roster_revision=0
           AND EXISTS (SELECT 1 FROM rooms r JOIN room_mutation_heads h ON h.room_id=r.id
               WHERE r.id=? AND r.title=? AND r.owner_principal_id=?
                 AND h.revision-? = h.last_event_sequence-?
                 AND h.last_event_sequence-? = (SELECT count(*) FROM durable_events e
                     WHERE e.room_id=r.id AND e.room_sequence>? AND e.room_sequence<=h.last_event_sequence
                       AND e.event_type='read.state.updated' AND e.actor_principal_id=r.owner_principal_id))
           AND NOT EXISTS (SELECT 1 FROM room_drafts WHERE room_id=?)
           AND NOT EXISTS (SELECT 1 FROM room_pins WHERE room_id=?)
           AND NOT EXISTS (SELECT 1 FROM room_invitations WHERE room_id=?)
           AND NOT EXISTS (SELECT 1 FROM room_turns WHERE room_id=?)
           AND NOT EXISTS (SELECT 1 FROM bot_room_grants WHERE room_id=?))"
    ).bind(id.as_str()).bind(SCRIPTED_DEMO_PRESET).bind(PURPOSE)
        .bind(id.as_str()).bind(story.title).bind(SEED_OWNER_PRINCIPAL_ID)
        .bind(saved.revision).bind(saved.last_sequence).bind(saved.last_sequence).bind(saved.last_sequence)
        .bind(id.as_str()).bind(id.as_str()).bind(id.as_str()).bind(id.as_str()).bind(id.as_str())
        .fetch_one(pool).await.map_err(invalid)?;
    if !eligible {
        return Err(protected());
    }
    Ok(id)
}

async fn clean_story(pool: &SqlitePool, id: &RoomId, now: &str) -> Result<(), AdminError> {
    // Advance the retention deadline only for previously verified rooms on
    // the locked disposable copy. A failed stage is never published.
    let updated=sqlx::query("UPDATE room_settings SET expires_at=min(expires_at,?)
                              WHERE room_id=? AND room_kind='temporary' AND room_status='active' AND preset_id=?")
        .bind(now).bind(id.as_str()).bind(SCRIPTED_DEMO_PRESET)
        .execute(pool).await.map_err(invalid)?;
    if updated.rows_affected() != 1 {
        return Err(protected());
    }
    let report = RoomLifecycleStore::new(pool.clone())
        .expire_temporary_room(id, now, Some("demo_cleanup"))
        .await
        .map_err(invalid)?;
    if report.purged_message_count != 4 {
        return Err(invalid(()));
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[path = "test_bed/tests.rs"]
mod tests;
