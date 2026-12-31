use super::*;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use terminalq_api::live_starter_seed::ensure_live_starter_workspace;

struct Stage(PathBuf);
impl Stage {
    async fn empty() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "tq-stage-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap().replace(':', "_")
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let stage = Self(root);
        let pool = stage.pool().await;
        ensure_live_starter_workspace(&pool, None, &current_utc_timestamp())
            .await
            .unwrap();
        close(pool).await;
        stage
    }
    async fn pool(&self) -> SqlitePool {
        open_local(&self.0.join("desk.sqlite3"), false)
            .await
            .unwrap()
    }
    async fn execute(&self, operation: &str, story: &str) -> Result<Value, AdminError> {
        // A real operator copies only the offline main file and its room registry.
        let dir = &self.0;
        for file in fs::read_dir(dir).unwrap() {
            let file = file.unwrap();
            let name = file.file_name();
            if !matches!(name.to_str(), Some("desk.sqlite3" | MANIFEST)) {
                if name == "desk.sqlite3-wal" {
                    assert_eq!(file.metadata().unwrap().len(), 0);
                }
                fs::remove_file(file.path()).unwrap();
            }
        }
        let command = parse(&[
            operation.into(),
            story.into(),
            "--stage".into(),
            dir.to_str().unwrap().into(),
        ])?;
        run(&command).await
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

async fn close(pool: SqlitePool) {
    let checkpoint: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(checkpoint, (0, 0, 0));
    pool.close().await;
}

async fn count(pool: &SqlitePool, query: &str) -> i64 {
    sqlx::query_scalar(query).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn test_bed_scenarios_are_scripted_threaded_searchable_and_reversible() {
    let stage = Stage::empty().await;
    let catalog = run(&Command::Catalog).await.unwrap();
    assert_eq!(catalog.as_array().unwrap().len(), 3);
    assert_eq!(
        stage.execute("load", "all").await.unwrap(),
        json!({"changed":["brief","earnings","risk"]})
    );
    assert_eq!(
        stage.execute("load", "risk").await.unwrap(),
        json!({"changed":[]})
    );
    let pool = stage.pool().await;
    ensure_live_starter_workspace(&pool, None, &current_utc_timestamp())
        .await
        .unwrap();
    let rooms = RoomLifecycleStore::new(pool.clone())
        .list_rooms(
            &PrincipalId::parse(SEED_OWNER_PRINCIPAL_ID).unwrap(),
            &current_utc_timestamp(),
        )
        .await
        .unwrap();
    assert_eq!(rooms.len(), 4);
    assert_eq!(count(&pool,"SELECT count(*) FROM room_settings WHERE room_kind='temporary' AND backup_excluded=1 AND durable_memory_enabled=0 AND temporary_ttl_hours=24").await,3);
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM rooms WHERE title LIKE 'Demo · %'"
        )
        .await,
        3
    );
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM room_messages WHERE title LIKE 'Demo · %'
            AND summary = '' AND length(body)>0 AND turn_id IS NULL AND bot_run_id IS NULL"
        )
        .await,
        12,
        "a scripted result must keep its label and never claim an executed turn or run"
    );
    assert_eq!(count(&pool,"SELECT count(*) FROM room_search_documents WHERE room_id IN (SELECT room_id FROM room_settings WHERE room_kind='temporary')").await,12);
    assert_eq!(count(&pool,"SELECT count(*) FROM room_messages WHERE parent_contribution_id IS NOT NULL AND stance='challenges'").await,3);
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM room_messages WHERE contribution_kind='synthesis'"
        )
        .await,
        3
    );
    assert_eq!(
        count(&pool, "SELECT count(*) FROM bot_room_grants").await,
        1
    );
    for table in ["room_turns", "room_bot_runs", "room_invitations"] {
        assert_eq!(
            count(&pool, &format!("SELECT count(*) FROM {table}")).await,
            0
        );
    }
    close(pool).await;
    assert_eq!(
        stage.execute("clean", "brief").await.unwrap(),
        json!({"changed":["brief"]})
    );
    assert_eq!(
        stage.execute("clean", "brief").await.unwrap(),
        json!({"changed":[]})
    );
    assert_eq!(
        stage.execute("load", "brief").await.unwrap(),
        json!({"changed":["brief"]})
    );
    stage.execute("clean", "all").await.unwrap();
    let pool = stage.pool().await;
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM room_settings WHERE room_status='active'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM rooms WHERE title='Private Desk'"
        )
        .await,
        1
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM room_messages").await, 0);
    assert_eq!(
        count(&pool, "SELECT count(*) FROM room_search_documents").await,
        0
    );
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM room_tombstones WHERE policy_reason='demo_cleanup'"
        )
        .await,
        4
    );
    assert_eq!(
        count(&pool, "SELECT count(*) FROM pragma_foreign_key_check").await,
        0
    );
    close(pool).await;
}

#[tokio::test]
async fn test_bed_cleanup_refuses_user_drafts_and_never_matches_by_title() {
    let stage = Stage::empty().await;
    stage.execute("load", "brief").await.unwrap();
    let pool = stage.pool().await;
    sqlx::query("UPDATE rooms SET title=? WHERE id IN (SELECT room_id FROM room_settings WHERE room_kind='persistent')")
        .bind(STORIES[0].title).execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO room_drafts(room_id,principal_id,body,addressing_json,updated_at)
        SELECT room_id,?,'Keep this draft','{}',? FROM room_settings WHERE room_kind='temporary'",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(current_utc_timestamp())
    .execute(&pool)
    .await
    .unwrap();
    close(pool).await;
    assert_eq!(
        stage.execute("clean", "all").await.unwrap_err().code,
        "demo_changed"
    );
    let pool = stage.pool().await;
    assert_eq!(count(&pool, "SELECT count(*) FROM room_drafts").await, 1);
    assert_eq!(count(&pool, "SELECT count(*) FROM room_messages").await, 4);
    sqlx::query("DELETE FROM room_drafts")
        .execute(&pool)
        .await
        .unwrap();
    close(pool).await;
    stage.execute("clean", "all").await.unwrap();
    let pool = stage.pool().await;
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM rooms WHERE title='Demo · Morning brief'"
        )
        .await,
        1
    );
    close(pool).await;
}

#[tokio::test]
async fn test_bed_protects_edited_rooms_even_with_the_right_registry() {
    let stage = Stage::empty().await;
    stage.execute("load", "risk").await.unwrap();
    let pool = stage.pool().await;
    sqlx::query("UPDATE rooms SET title='My follow-up' WHERE id IN (SELECT room_id FROM room_settings WHERE room_kind='temporary')")
        .execute(&pool).await.unwrap();
    close(pool).await;
    assert_eq!(
        stage.execute("clean", "risk").await.unwrap_err().code,
        "demo_changed"
    );
}

#[tokio::test]
async fn test_bed_rejects_workspace_paths_aliases_and_ambient_defaults() {
    let stage = Stage::empty().await;
    for raw in [
        vec!["load"],
        vec!["clear", "all", "--stage", "/tmp"],
        vec!["load", "bad", "--stage", "/tmp"],
        vec!["load", "all", "--home", "/tmp"],
        vec!["clean", "all", "--stage", "."],
    ] {
        assert!(parse(&raw.into_iter().map(str::to_owned).collect::<Vec<_>>()).is_err());
    }
    let path = stage.0.join("desk.sqlite3");
    let alias = stage.0.join("accounts.sqlite3");
    fs::hard_link(&path, &alias).unwrap();
    assert!(read_stage(&stage.0).is_err());
    fs::remove_file(&alias).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(read_stage(&stage.0).is_err());
}

async fn story_room(pool: &SqlitePool) -> RoomId {
    let id: String = sqlx::query_scalar(
        "SELECT room_id FROM room_settings WHERE room_kind='temporary' AND room_status='active'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    RoomId::parse(id).unwrap()
}

#[tokio::test]
async fn test_bed_only_read_progress_is_safe_to_clean() {
    use terminalq_store::user_room_state::{
        ReadingPositionPatch, UpdateReadStateCommand, UserRoomStateStore,
    };
    let stage = Stage::empty().await;
    for complete_history in [true, false] {
        stage.execute("load", "brief").await.unwrap();
        let pool = stage.pool().await;
        let room = story_room(&pool).await;
        UserRoomStateStore::new(pool.clone())
            .update_read_state(UpdateReadStateCommand {
                room_id: room.clone(),
                actor_principal_id: PrincipalId::parse(SEED_OWNER_PRINCIPAL_ID).unwrap(),
                last_read_seq: 0,
                reading_position: ReadingPositionPatch::Unchanged,
                mark_all_read: true,
                expected_revision: None,
                now: current_utc_timestamp(),
            })
            .await
            .unwrap();
        if !complete_history {
            let result = sqlx::query(
                "DELETE FROM durable_events WHERE room_id=? AND event_type='read.state.updated'",
            )
            .bind(room.as_str())
            .execute(&pool)
            .await
            .unwrap();
            assert_eq!(result.rows_affected(), 1);
        }
        close(pool).await;
        let result = stage.execute("clean", "brief").await;
        if complete_history {
            assert_eq!(result.unwrap()["changed"], json!(["brief"]));
        } else {
            assert_eq!(result.unwrap_err().code, "demo_changed");
        }
    }
}

#[tokio::test]
async fn test_bed_rejects_missing_or_unrelated_registration_before_writing() {
    let stage = Stage::empty().await;
    let empty = fs::read(stage.0.join("desk.sqlite3")).unwrap();
    stage.execute("load", "all").await.unwrap();
    let registration = stage.0.join(MANIFEST);
    let manifest = fs::read(&registration).unwrap();
    fs::remove_file(&registration).unwrap();
    assert!(stage.execute("load", "all").await.is_err());
    let pool = stage.pool().await;
    assert_eq!(count(&pool, "SELECT count(*) FROM room_messages").await, 12);
    close(pool).await;
    fs::write(&registration, manifest).unwrap();
    fs::set_permissions(&registration, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(stage.0.join("desk.sqlite3"), empty).unwrap();
    assert!(stage.execute("load", "all").await.is_err());
    assert!(stage.execute("clean", "all").await.is_err());
}

#[tokio::test]
async fn test_bed_demo_authors_cannot_schedule_work_after_reopening() {
    use terminalq_domain::addressing::{AddressingMode, AddressingSelection};
    use terminalq_store::messages::{CreateMessageCommand, PreviewMessageCommand};
    let stage = Stage::empty().await;
    stage.execute("load", "brief").await.unwrap();
    let pool = stage.pool().await;
    let now = current_utc_timestamp();
    ensure_live_starter_workspace(&pool, None, &now)
        .await
        .unwrap();
    let room_id = story_room(&pool).await;
    let owner = PrincipalId::parse(SEED_OWNER_PRINCIPAL_ID).unwrap();
    let store = MessageStore::new(pool.clone());
    let addressing = AddressingSelection {
        mode: AddressingMode::ExplicitSelection,
        selected_principal_ids: vec![speaker("atlas").unwrap()],
        ..Default::default()
    };
    let body = "Which notice would settle this?".to_owned();
    let preview = store
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: owner.clone(),
            body: body.clone(),
            parent_contribution_id: None,
            addressing: addressing.clone(),
            active_display_filter_principal_ids: vec![],
            now: now.clone(),
        })
        .await
        .unwrap();
    assert_eq!(preview.estimated_bot_runs, 0);
    store
        .create_message(CreateMessageCommand {
            room_id,
            actor_principal_id: owner,
            body,
            parent_contribution_id: None,
            addressing,
            starter_id: None,
            expected_roster_revision: 0,
            expected_policy_revision: 0,
            idempotency_key: IdempotencyKey::parse("demo_followup").unwrap(),
            now,
        })
        .await
        .unwrap();
    for table in ["room_turns", "room_bot_runs"] {
        assert_eq!(
            count(&pool, &format!("SELECT count(*) FROM {table}")).await,
            0
        );
    }
    close(pool).await;
    assert_eq!(
        stage.execute("clean", "brief").await.unwrap_err().code,
        "demo_changed"
    );
}

#[tokio::test]
async fn test_bed_cleanup_all_checks_the_last_room_before_cleaning_the_first() {
    let stage = Stage::empty().await;
    stage.execute("load", "all").await.unwrap();
    let pool = stage.pool().await;
    sqlx::query(
        "INSERT INTO room_drafts(room_id,principal_id,body,addressing_json,updated_at)
        SELECT id,?,'Keep this draft','{}',? FROM rooms WHERE title=?",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(current_utc_timestamp())
    .bind(STORIES.last().unwrap().title)
    .execute(&pool)
    .await
    .unwrap();
    close(pool).await;
    assert_eq!(
        stage.execute("clean", "all").await.unwrap_err().code,
        "demo_changed"
    );
    let pool = stage.pool().await;
    assert_eq!(count(&pool, "SELECT count(*) FROM room_messages").await, 12);
    assert_eq!(count(&pool, "SELECT count(*) FROM room_drafts").await, 1);
    assert_eq!(
        count(&pool, "SELECT count(*) FROM room_tombstones").await,
        0
    );
    close(pool).await;
}
