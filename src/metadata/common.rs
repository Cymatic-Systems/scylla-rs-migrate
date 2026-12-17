use std::collections::HashSet;

use crate::metadata::migration_errors::MigrationError;
use crate::metadata::{schema_utils, METADATA_CONSISTENCY};
use crate::scylla_session_wrapper::Session;
use scylla::response::query_result::QueryRowsResult;
use scylla::statement::SerialConsistency;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Computes a deterministic UUID for the current schema of `keyspace` by hashing its structure.
///
/// # Errors
///
/// Returns `Err` if the keyspace is not found, any system_schema query fails, schema
/// serialization fails, or the resulting hash cannot be converted to a UUID.
pub async fn compute_current_schema_uuid(
    session: &Session,
    keyspace: &str,
) -> Result<Uuid, MigrationError> {
    let schema = schema_utils::query_schema_data(session, keyspace).await?;

    let schema_json = serde_json::to_string_pretty(&schema)
        .map_err(MigrationError::UnableToSerializeSchema)?;

    #[cfg(debug_assertions)]
    log::trace!("DB Schema: {}", schema_json);

    let mut hasher = Sha256::new();
    hasher.update(&schema_json);
    let bytes = hasher.finalize();

    let Ok(schema_version_uuid) = uuid::Builder::from_slice(&bytes[0..16]) else {
        return Err(MigrationError::InvalidSchemaUuid);
    };
    let uuid = schema_version_uuid.into_uuid();

    log::trace!("Computed schema version: {}", uuid);
    Ok(uuid)
}

/// Verifies that the live schema of `keyspace` matches the version stored in the metadata table.
///
/// # Errors
///
/// Returns `Err` if the metadata query fails, no metadata row exists, or the stored
/// schema version does not match the current schema (`MigrationError::SchemaMismatch`).
pub async fn check_schema_consistency(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    let current = compute_current_schema_uuid(session, keyspace).await?;

    let mut prepared = session
        .prepare(format!(
            "SELECT schema_version FROM {metadata_keyspace}.migrations_metadata WHERE ks = ?"
        ))
        .await?;
    prepared.set_consistency(METADATA_CONSISTENCY);

    let result = session.execute(&prepared, (keyspace,)).await?;
    let rows_result = result.into_rows_result()?;

    if let Some(row) = rows_result.rows::<(Uuid,)>()?.next() {
        let (stored,) = row.map_err(|_| MigrationError::InvalidMigrationData)?;
        return if stored == current {
            Ok(())
        } else {
            Err(MigrationError::SchemaMismatch)
        };
    }
    Err(MigrationError::InvalidMigrationData)
}

/// Records a successfully applied migration `tag` with its source `checksum` and a snapshot
/// of the keyspace schema as it stands after the migration completed.
///
/// # Errors
///
/// Returns `Err` if computing the schema snapshot or the INSERT query fails.
pub async fn add_successful_migration(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
    checksum: &str,
) -> Result<(), MigrationError> {
    let schema_snapshot = compute_current_schema_uuid(session, keyspace).await?;

    let mut prepared = session
        .prepare(format!(
            "INSERT INTO {metadata_keyspace}.migrations
             (ks, name, checksum, status, applied_at, schema_snapshot)
             VALUES (?, ?, ?, 'APPLIED', toTimestamp(now()), ?)"
        ))
        .await?;
    prepared.set_consistency(METADATA_CONSISTENCY);
    session.execute(&prepared, (keyspace, tag, checksum, schema_snapshot)).await?;
    Ok(())
}

/// Overwrites the stored checksum for an already-applied migration `tag`.
///
/// # Errors
///
/// Returns `Err` if the UPDATE query fails.
pub async fn update_migration_checksum(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
    checksum: &str,
) -> Result<(), MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "UPDATE {metadata_keyspace}.migrations SET checksum = ? WHERE ks = ? AND name = ?"
        ))
        .await?;
    prepared.set_consistency(METADATA_CONSISTENCY);
    session.execute(&prepared, (checksum, keyspace, tag)).await?;
    Ok(())
}

/// The recorded state of a single migration in the metadata table.
pub enum MigrationRecord {
    /// Migration was applied successfully.
    Applied { checksum: String },
    /// Migration's `up` ran but `down` also failed, leaving the database in an unknown
    /// state. No further migrations can run until this is resolved.
    Failed,
}

/// Returns the recorded state for a single migration `tag` in `keyspace`.
///
/// - `Ok(None)`: migration has not been recorded.
/// - `Ok(Some(MigrationRecord::Applied))`: migration completed successfully.
/// - `Ok(Some(MigrationRecord::Failed))`: migration failed and rollback also failed.
///
/// # Errors
///
/// Returns `Err` if the SELECT query fails.
pub async fn fetch_migration_state(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
) -> Result<Option<MigrationRecord>, MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "SELECT checksum, status FROM {metadata_keyspace}.migrations WHERE ks = ? AND name = ?"
        ))
        .await?;
    prepared.set_consistency(METADATA_CONSISTENCY);

    let result = session.execute(&prepared, (keyspace, tag)).await?;
    let maybe_row = result
        .into_rows_result()?
        .maybe_first_row::<(Option<String>, Option<String>)>()?;

    maybe_row
        .map(|(checksum, status)| {
            if status.as_deref() == Some("APPLIED") {
                checksum
                    .map(|c| MigrationRecord::Applied { checksum: c })
                    .ok_or(MigrationError::InvalidMigrationData)
            } else {
                Ok(MigrationRecord::Failed)
            }
        })
        .transpose()
}

/// Records a migration `tag` that failed without a successful rollback.
///
/// # Errors
///
/// Returns `Err` if the INSERT query fails.
pub(crate) async fn record_failed_migration(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
    checksum: &str,
) -> Result<(), MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "INSERT INTO {metadata_keyspace}.migrations (ks, name, checksum, status, applied_at)
             VALUES (?, ?, ?, 'FAILED', toTimestamp(now()))"
        ))
        .await?;
    prepared.set_consistency(METADATA_CONSISTENCY);
    session.execute(&prepared, (keyspace, tag, checksum)).await?;
    Ok(())
}

/// Updates the stored schema version for `keyspace` to reflect the current live schema.
///
/// The write is conditional on `lock_uuid` still holding the migration lock, so only the
/// lock holder can record a schema version.
///
/// # Errors
///
/// Returns `Err(LockExpired)` if the lock is no longer held by `lock_uuid`, or `Err` if
/// computing the current schema UUID or the LWT query fails.
pub async fn update_migration_metadata(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    lock_uuid: Uuid,
) -> Result<(), MigrationError> {
    let current = compute_current_schema_uuid(session, keyspace).await?;

    let mut prepared = session
        .prepare(format!(
            "UPDATE {metadata_keyspace}.migrations_metadata SET schema_version = ? WHERE ks = ? IF locked_by = ?"
        ))
        .await?;
    prepared.set_consistency(METADATA_CONSISTENCY);
    prepared.set_serial_consistency(Some(SerialConsistency::Serial));

    let result = session.execute(&prepared, (current, keyspace, lock_uuid)).await?;
    if lwt_applied(&result.into_rows_result()?)? {
        Ok(())
    } else {
        Err(MigrationError::LockExpired)
    }
}

/// Removes the metadata record for `tag` from `keyspace`.
///
/// # Errors
///
/// Returns `Err` if the DELETE query fails.
pub async fn delete_migration_record(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
) -> Result<(), MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "DELETE FROM {metadata_keyspace}.migrations WHERE ks = ? AND name = ?"
        ))
        .await?;
    prepared.set_consistency(METADATA_CONSISTENCY);
    session.execute(&prepared, (keyspace, tag)).await?;
    Ok(())
}

/// Returns the set of migration tags already applied to `keyspace`.
///
/// # Errors
///
/// Returns `Err` if the SELECT query fails.
pub async fn get_executed_migrations(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<HashSet<String>, MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "SELECT name FROM {metadata_keyspace}.migrations WHERE ks = ?"
        ))
        .await?;
    prepared.set_consistency(METADATA_CONSISTENCY);

    let result = session.execute(&prepared, (keyspace,)).await?;
    let rows_result = result.into_rows_result()?;

    let mut migrations = HashSet::new();
    for row in rows_result.rows::<(String,)>()? {
        let (name,) = row.map_err(|_| MigrationError::InvalidMigrationData)?;
        migrations.insert(name);
    }
    Ok(migrations)
}

/// Attempts to acquire the distributed CAS migration lock for `keyspace`.
///
/// Returns `Some(uuid)` if the lock was acquired, or `None` if another node holds it.
///
/// # Errors
///
/// Returns `Err` if the LWT query fails or the result row is missing.
pub async fn lock_schema_updates(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    schema_lock_ttl: i64,
) -> Result<Option<Uuid>, MigrationError> {
    let lock_uuid = Uuid::new_v4();
    let host = hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "unknown".to_owned());
    let lock_holder = format!("{}:{}", host, std::process::id());

    // TTL cannot be passed as a bound parameter in LWT statements
    let mut prepared = session
        .prepare(format!(
            "UPDATE {metadata_keyspace}.migrations_metadata USING TTL {schema_lock_ttl}
             SET locked_by = ?, locked_by_host = ?, locked_at = toTimestamp(now())
             WHERE ks = ? IF locked_by = NULL"
        ))
        .await?;
    prepared.set_consistency(METADATA_CONSISTENCY);
    prepared.set_serial_consistency(Some(SerialConsistency::Serial));

    let result = session.execute(&prepared, (lock_uuid, &lock_holder, keyspace)).await?;
    let applied = lwt_applied(&result.into_rows_result()?)?;
    Ok(applied.then_some(lock_uuid))
}

/// Releases the distributed CAS migration lock for `keyspace` if `lock_uuid` still matches.
///
/// Returns `true` if the lock was released, `false` if `lock_uuid` did not match (another
/// node's lock or the TTL already expired it).
///
/// # Errors
///
/// Returns `Err` if the LWT query fails or the result row is missing.
pub async fn unlock_schema_updates(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    lock_uuid: Uuid,
) -> Result<bool, MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "UPDATE {metadata_keyspace}.migrations_metadata
             SET locked_by = NULL, locked_by_host = NULL, locked_at = NULL WHERE ks = ? IF locked_by = ?"
        ))
        .await?;
    prepared.set_consistency(METADATA_CONSISTENCY);
    prepared.set_serial_consistency(Some(SerialConsistency::Serial));

    let result = session.execute(&prepared, (keyspace, lock_uuid)).await?;
    lwt_applied(&result.into_rows_result()?)
}

/// Reads the `[applied]` flag from the result of a conditional (LWT) statement.
///
/// Cassandra returns only `[applied]` when the condition was met and `[applied]` plus the
/// conditioned column(s) when it was not; `ScyllaDB` always returns both. Only the first
/// column is read, so either shape works.
fn lwt_applied(rows: &QueryRowsResult) -> Result<bool, MigrationError> {
    let applied = if rows.column_specs().len() >= 2 {
        rows.maybe_first_row::<(bool, Option<Uuid>)>()?.map(|(a, _)| a)
    } else {
        rows.maybe_first_row::<(bool,)>()?.map(|(a,)| a)
    };
    applied.ok_or(MigrationError::InvalidMigrationData)
}
