//! Principal- and operation-scoped idempotency fingerprints and replay records.

use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;

/// SHA-256 fingerprint of the canonical semantic request.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestFingerprint([u8; 32]);

impl RequestFingerprint {
    /// Hashes a canonical request representation including operation, path
    /// parameters, conditional revision and body. Generated identifiers and
    /// timestamps that change between transport retries should not be included.
    pub fn from_bytes(request: impl AsRef<[u8]>) -> Self {
        Self(Sha256::digest(request.as_ref()).into())
    }

    /// Reconstructs a stored fingerprint digest without rehashing the payload.
    pub fn from_sha256(digest: [u8; 32]) -> Self {
        Self(digest)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

#[derive(Debug)]
pub(crate) struct StoredIdempotencyRecord {
    pub request_fingerprint: Vec<u8>,
    pub room_id: String,
    pub resource_id: String,
    pub room_revision: i64,
    pub entity_revision: i64,
    pub first_event_sequence: i64,
    pub last_event_sequence: i64,
    pub created_at: String,
}

type StoredIdempotencyRow = (Vec<u8>, String, String, i64, i64, i64, i64, String);

pub(crate) async fn load_record(
    connection: &mut SqliteConnection,
    principal_id: &PrincipalId,
    operation: &str,
    key: &IdempotencyKey,
) -> Result<Option<StoredIdempotencyRecord>, sqlx::Error> {
    let row: Option<StoredIdempotencyRow> = sqlx::query_as(
        "SELECT request_fingerprint, room_id, resource_id, room_revision, entity_revision, first_event_sequence, last_event_sequence, created_at \
         FROM idempotency_records \
         WHERE principal_id = ? AND operation = ? AND idempotency_key = ?",
    )
    .bind(principal_id.as_str())
    .bind(operation)
    .bind(key.as_str())
    .fetch_optional(connection)
    .await?;
    Ok(row.map(
        |(
            request_fingerprint,
            room_id,
            resource_id,
            room_revision,
            entity_revision,
            first_event_sequence,
            last_event_sequence,
            created_at,
        )| StoredIdempotencyRecord {
            request_fingerprint,
            room_id,
            resource_id,
            room_revision,
            entity_revision,
            first_event_sequence,
            last_event_sequence,
            created_at,
        },
    ))
}

pub(crate) struct NewIdempotencyRecord<'a> {
    pub principal_id: &'a PrincipalId,
    pub room_id: &'a RoomId,
    pub operation: &'a str,
    pub key: &'a IdempotencyKey,
    pub request_fingerprint: &'a RequestFingerprint,
    pub resource_id: &'a str,
    pub room_revision: i64,
    pub entity_revision: i64,
    pub first_event_sequence: i64,
    pub last_event_sequence: i64,
    pub created_at: &'a str,
}

pub(crate) async fn insert_record(
    connection: &mut SqliteConnection,
    record: NewIdempotencyRecord<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO idempotency_records ( \
             principal_id, room_id, operation, idempotency_key, request_fingerprint, resource_id, \
             room_revision, entity_revision, first_event_sequence, last_event_sequence, created_at \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(record.principal_id.as_str())
    .bind(record.room_id.as_str())
    .bind(record.operation)
    .bind(record.key.as_str())
    .bind(record.request_fingerprint.as_bytes().as_slice())
    .bind(record.resource_id)
    .bind(record.room_revision)
    .bind(record.entity_revision)
    .bind(record.first_event_sequence)
    .bind(record.last_event_sequence)
    .bind(record.created_at)
    .execute(connection)
    .await?;
    Ok(())
}
