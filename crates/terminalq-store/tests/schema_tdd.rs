use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::str::FromStr;

const INITIAL_MIGRATION: &str = include_str!("../migrations/0001_initial.sql");

async fn migrated_pool() -> sqlx::SqlitePool {
    let options = SqliteConnectOptions::from_str("sqlite::memory:")
        .expect("sqlite options")
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("connect sqlite memory");
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply initial migration");
    pool
}

#[tokio::test]
async fn migration_persists_stable_identities_ownership_and_room_scope() {
    let pool = migrated_pool().await;
    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_owner', 'human', 'Desk Owner', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("insert human principal");
    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_bot', 'bot', 'Wire Bot', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("insert bot principal");
    let kinds: Vec<(String, String)> =
        sqlx::query_as("SELECT id, kind FROM principals ORDER BY id")
            .fetch_all(&pool)
            .await
            .expect("read principals");
    assert_eq!(
        kinds,
        vec![
            ("prn_bot".to_string(), "bot".to_string()),
            ("prn_owner".to_string(), "human".to_string())
        ]
    );

    sqlx::query("INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_night_wire', 'prn_owner', 'Night Wire', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("insert room");
    sqlx::query("INSERT INTO room_members (room_id, principal_id, role) VALUES ('room_night_wire', 'prn_owner', 'owner')")
        .execute(&pool)
        .await
        .expect("insert owner member");
    sqlx::query("INSERT INTO room_members (room_id, principal_id, role) VALUES ('room_night_wire', 'prn_bot', 'member')")
        .execute(&pool)
        .await
        .expect("insert bot member");

    sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_private_01', 'prn_owner', NULL, '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("insert privately owned resource");
    sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_room_01', NULL, 'room_night_wire', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("insert room-scoped resource");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM resources")
        .fetch_one(&pool)
        .await
        .expect("count resources");
    assert_eq!(count, 2);
}

#[tokio::test]
async fn schema_rejects_unknown_kinds_missing_or_dual_scope_and_bad_references() {
    let pool = migrated_pool().await;
    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_owner', 'human', 'Desk Owner', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("owner principal");
    sqlx::query("INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_night_wire', 'prn_owner', 'Night Wire', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("room");

    let null_principal = sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES (NULL, 'human', 'No Id', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(null_principal.is_err(), "NULL principal id must fail");
    let null_room = sqlx::query("INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES (NULL, 'prn_owner', 'No Id', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(null_room.is_err(), "NULL room id must fail");
    let null_member = sqlx::query("INSERT INTO room_members (room_id, principal_id, role) VALUES (NULL, 'prn_owner', 'member')")
        .execute(&pool)
        .await;
    assert!(null_member.is_err(), "NULL member room id must fail");
    let null_resource = sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES (NULL, 'prn_owner', NULL, '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(
        null_resource.is_err(),
        "NULL resource id must fail stable identity"
    );

    let bad_kind = sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_bad', 'service', 'Bad', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(bad_kind.is_err(), "unknown principal kind must fail");

    let no_scope = sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_none', NULL, NULL, '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(
        no_scope.is_err(),
        "resource without ownership or room scope must fail"
    );

    let dual_scope = sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_both', 'prn_owner', 'room_night_wire', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(
        dual_scope.is_err(),
        "resource with ambiguous dual scope must fail"
    );

    let bad_owner = sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_bad_owner', 'prn_missing', NULL, '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(
        bad_owner.is_err(),
        "unknown owner principal must fail foreign key"
    );

    let bad_room = sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_bad_room', NULL, 'room_missing', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(bad_room.is_err(), "unknown room must fail foreign key");

    sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_private_01', 'prn_owner', NULL, '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("valid private resource");
    let duplicate = sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_private_01', 'prn_owner', NULL, '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(
        duplicate.is_err(),
        "stable resource identity must be unique"
    );
}
