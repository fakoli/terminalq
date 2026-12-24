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
    let owner_role: String = sqlx::query_scalar("SELECT role FROM room_members WHERE room_id = 'room_night_wire' AND principal_id = 'prn_owner'")
        .fetch_one(&pool)
        .await
        .expect("owner membership created by trigger");
    assert_eq!(owner_role, "owner");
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

#[tokio::test]
async fn schema_enforces_identifier_grammar_owner_membership_and_whitespace_rules() {
    let pool = migrated_pool().await;
    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_owner', 'human', 'Desk Owner', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("owner principal");
    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_bot', 'bot', 'Wire Bot', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("bot principal");

    let bad_upper = sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('Bad Upper', 'human', 'Bad', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(
        bad_upper.is_err(),
        "uppercase or spaced identifier must fail"
    );
    let bad_space = sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res bad', 'prn_owner', NULL, '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(bad_space.is_err(), "identifier with whitespace must fail");
    let blank_name = sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_blank', 'human', ' \t\n', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(
        blank_name.is_err(),
        "whitespace-only display name must fail"
    );
    let blank_title = sqlx::query("INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_blank', 'prn_owner', ' \t\n', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(blank_title.is_err(), "whitespace-only room title must fail");
    let bot_owner = sqlx::query("INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_bot', 'prn_bot', 'Bot Room', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(bot_owner.is_err(), "bot may not own a room");

    sqlx::query("INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_night_wire', 'prn_owner', 'Night Wire', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("room with auto owner membership");
    let owner_member_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM room_members WHERE room_id = 'room_night_wire' AND principal_id = 'prn_owner' AND role = 'owner'")
        .fetch_one(&pool)
        .await
        .expect("owner membership count");
    assert_eq!(owner_member_count, 1);

    let fake_owner_role = sqlx::query("INSERT INTO room_members (room_id, principal_id, role) VALUES ('room_night_wire', 'prn_bot', 'owner')")
        .execute(&pool)
        .await;
    assert!(
        fake_owner_role.is_err(),
        "non-owner may not hold owner role"
    );
    let remove_owner = sqlx::query(
        "DELETE FROM room_members WHERE room_id = 'room_night_wire' AND principal_id = 'prn_owner'",
    )
    .execute(&pool)
    .await;
    assert!(remove_owner.is_err(), "owner membership may not be deleted");
    let demote_owner = sqlx::query("UPDATE room_members SET role = 'member' WHERE room_id = 'room_night_wire' AND principal_id = 'prn_owner'")
        .execute(&pool)
        .await;
    assert!(
        demote_owner.is_err(),
        "owner membership role may not be changed"
    );
    let change_owner =
        sqlx::query("UPDATE rooms SET owner_principal_id = 'prn_bot' WHERE id = 'room_night_wire'")
            .execute(&pool)
            .await;
    assert!(change_owner.is_err(), "room owner is immutable");
    sqlx::query("INSERT INTO room_members (room_id, principal_id, role) VALUES ('room_night_wire', 'prn_bot', 'member')")
        .execute(&pool)
        .await
        .expect("bot member is allowed");
    let promote_member_to_owner =
        sqlx::query("UPDATE room_members SET role = 'owner' WHERE room_id = 'room_night_wire' AND principal_id = 'prn_bot'")
            .execute(&pool)
            .await;
    assert!(
        promote_member_to_owner.is_err(),
        "a non-owner member may not be promoted to owner role"
    );
    let change_owner_kind =
        sqlx::query("UPDATE principals SET kind = 'bot' WHERE id = 'prn_owner'")
            .execute(&pool)
            .await;
    assert!(
        change_owner_kind.is_err(),
        "principal kind must be immutable after room ownership is established"
    );
    let replace_owner_membership = sqlx::query("INSERT OR REPLACE INTO room_members (room_id, principal_id, role) VALUES ('room_night_wire', 'prn_owner', 'member')")
        .execute(&pool)
        .await;
    assert!(
        replace_owner_membership.is_err(),
        "REPLACE must not demote the room owner membership"
    );
    let replace_principal_kind = sqlx::query("INSERT OR REPLACE INTO principals (id, kind, display_name, created_at) VALUES ('prn_bot', 'human', 'Wire Bot', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(
        replace_principal_kind.is_err(),
        "REPLACE must not change an existing principal kind"
    );
    let replace_room_owner = sqlx::query("INSERT OR REPLACE INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_night_wire', 'prn_bot', 'Night Wire', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(
        replace_room_owner.is_err(),
        "REPLACE must not change the room owner"
    );
    sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_private_01', 'prn_owner', NULL, '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("seed resource for immutability tests");
    let update_resource_scope = sqlx::query("UPDATE resources SET owner_principal_id = NULL, room_id = 'room_night_wire' WHERE id = 'res_private_01'")
        .execute(&pool)
        .await;
    assert!(
        update_resource_scope.is_err(),
        "resource ownership or room scope may not be reassigned by UPDATE"
    );
    let replace_via_update = sqlx::query("UPDATE OR REPLACE room_members SET principal_id = 'prn_owner', role = 'member' WHERE room_id = 'room_night_wire' AND principal_id = 'prn_bot'")
        .execute(&pool)
        .await;
    assert!(
        replace_via_update.is_err(),
        "UPDATE OR REPLACE must not demote the room owner membership"
    );
    let rename_resource =
        sqlx::query("UPDATE resources SET id = 'res_renamed' WHERE id = 'res_private_01'")
            .execute(&pool)
            .await;
    assert!(rename_resource.is_err(), "resource identity is immutable");
    let prefix = sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_private_02', 'prn_owner', NULL, '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(prefix.is_ok(), "seed colliding resource target");
    let replace_resource = sqlx::query(
        "UPDATE OR REPLACE resources SET id = 'res_private_02' WHERE id = 'res_private_01'",
    )
    .execute(&pool)
    .await;
    assert!(
        replace_resource.is_err(),
        "UPDATE OR REPLACE resource id collision is rejected"
    );
    let _seed_human =
        sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_human', 'human', 'Unreferenced Human', '2026-01-01T00:00:00Z')")
            .execute(&pool)
            .await
            .expect("seed unreferenced human principal");
    let rename_principal =
        sqlx::query("UPDATE principals SET id = 'prn_renamed' WHERE id = 'prn_human'")
            .execute(&pool)
            .await;
    assert!(rename_principal.is_err(), "principal identity is immutable");
    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_bot_two', 'bot', 'Second Bot', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("seed second bot principal");
    let replace_principal =
        sqlx::query("UPDATE OR REPLACE principals SET id = 'prn_bot_two' WHERE id = 'prn_human'")
            .execute(&pool)
            .await;
    assert!(
        replace_principal.is_err(),
        "UPDATE OR REPLACE principal id collision is rejected"
    );
    let nul_principal = sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_owner' || char(0) || ' Bad', 'human', 'Nul Principal', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(nul_principal.is_err(), "embedded NUL principal id rejected");
    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_nul_room_owner', 'human', 'Nul Room Owner', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("seed room owner for NUL room check");
    let nul_room = sqlx::query("INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_nul' || char(0) || ' Bad', 'prn_nul_room_owner', 'Bad Room', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(nul_room.is_err(), "embedded NUL room id rejected");
    let nul_resource = sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_priv_01' || char(0) || ' Bad', 'prn_owner', NULL, '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await;
    assert!(nul_resource.is_err(), "embedded NUL resource id rejected");
}
