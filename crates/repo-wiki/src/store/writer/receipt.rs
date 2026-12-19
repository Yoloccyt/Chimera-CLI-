use nexus_contracts::knowledge::IdempotencyKey;
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::error::WikiError;
use crate::store::WriteReceipt;

pub(super) fn read_write_receipt(
    conn: &Connection,
    key: &IdempotencyKey,
) -> Result<Option<WriteReceipt>, WikiError> {
    conn.query_row(
        "SELECT entry_id, created, changed, reason FROM wiki_write_receipts
         WHERE idempotency_key = ?1;",
        [key.as_str()],
        |row| {
            Ok(WriteReceipt {
                entry_id: row.get(0)?,
                created: row.get::<_, i64>(1)? != 0,
                changed: row.get::<_, i64>(2)? != 0,
                replayed: false,
                reason: serde_json::from_str(&row.get::<_, String>(3)?).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        3,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
            })
        },
    )
    .optional()
    .map_err(WikiError::from)
}

pub(super) fn receipt_request_digest(
    conn: &Connection,
    key: &IdempotencyKey,
) -> Result<String, WikiError> {
    conn.query_row(
        "SELECT request_digest FROM wiki_write_receipts WHERE idempotency_key = ?1;",
        [key.as_str()],
        |row| row.get(0),
    )
    .map_err(WikiError::from)
}

pub(super) fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
