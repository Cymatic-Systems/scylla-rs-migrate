use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::metadata::migration_errors::MigrationError;
use crate::metadata::schema_utils;
use crate::scylla_session_wrapper::Session;
use scylla::response::query_result::QueryRowsResult;
use scylla::statement::prepared::PreparedStatement;
use scylla::value::CqlTimestamp;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// The structure of a keyspace at one point in time: the serialized snapshot and the
/// version UUID derived from it.
pub(crate) struct SchemaSnapshot {
    pub json: String,
    pub version: Uuid,
}

/// Captures the current structure of `keyspace`.
pub(crate) async fn current_schema_snapshot(session: &Session, keyspace: &str) -> Result<SchemaSnapshot, MigrationError> {
    let schema = schema_utils::query_schema_data(session, keyspace).await?;
    let json = serde_json::to_string(&schema).map_err(MigrationError::UnableToSerializeSchema)?;
    log::trace!("Schema of keyspace {keyspace}: {json}");

    let hash = Sha256::digest(json.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash[..16]);
    let version = uuid::Builder::from_bytes(bytes).into_uuid();
    log::trace!("Computed schema version: {version}");
    Ok(SchemaSnapshot { json, version })
}

/// Computes a deterministic UUID for the current structure of `keyspace`.
///
/// # Errors
///
/// Returns `Err` if the keyspace is not found, any `system_schema` query fails, or schema
/// serialization fails.
pub async fn compute_current_schema_uuid(session: &Session, keyspace: &str) -> Result<Uuid, MigrationError> {
    Ok(current_schema_snapshot(session, keyspace).await?.version)
}

/// Applies the session's metadata consistency to a statement that reads or writes the
/// metadata tables.
pub(crate) fn with_metadata_consistency(session: &Session, mut prepared: PreparedStatement) -> PreparedStatement {
    let level = session.metadata_consistency();
    prepared.set_consistency(level.consistency());
    prepared.set_serial_consistency(Some(level.serial()));
    prepared
}

/// Compares the live structure of `keyspace` with the snapshot stored by the last run.
///
/// Returns `None` if they match, or the list of differences if they do not. The list is
/// empty when no snapshot is stored to compare against.
pub(crate) async fn schema_drift(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<Option<Vec<String>>, MigrationError> {
    let current = current_schema_snapshot(session, keyspace).await?;

    let prepared = session
        .prepare(format!(
            "SELECT schema_version, schema_snapshot FROM {metadata_keyspace}.migrations_metadata WHERE ks = ?"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);

    let result = session.execute(&prepared, (keyspace,)).await?;
    let (stored_version, stored_snapshot) = result
        .into_rows_result()?
        .maybe_first_row::<(Option<Uuid>, Option<String>)>()?
        .ok_or_else(|| MigrationError::InvalidMigrationData(format!("no metadata row for keyspace '{keyspace}'")))?;

    if stored_version == Some(current.version) {
        return Ok(None);
    }
    let differences = stored_snapshot
        .map(|stored| schema_utils::diff_snapshots(&stored, &current.json))
        .unwrap_or_default();
    Ok(Some(differences))
}

/// Verifies that the live structure of `keyspace` matches the version stored in the
/// metadata table.
///
/// # Errors
///
/// Returns `Err(SchemaMismatch)` listing the differences if the schema changed outside the
/// migration system, or `Err` if the metadata query fails or no metadata row exists.
pub async fn check_schema_consistency(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    match schema_drift(session, keyspace, metadata_keyspace).await? {
        None => Ok(()),
        Some(differences) => Err(MigrationError::SchemaMismatch { keyspace: keyspace.to_owned(), differences }),
    }
}

/// Records a successfully applied migration `tag` with its source `checksum` and the
/// schema version of the keyspace right after the migration completed.
///
/// # Errors
///
/// Returns `Err` if computing the schema version or the INSERT query fails.
pub async fn add_successful_migration(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
    checksum: &str,
) -> Result<(), MigrationError> {
    let schema_snapshot = compute_current_schema_uuid(session, keyspace).await?;

    let prepared = session
        .prepare(format!(
            "INSERT INTO {metadata_keyspace}.migrations
             (ks, name, checksum, status, applied_at, schema_snapshot)
             VALUES (?, ?, ?, 'APPLIED', toTimestamp(now()), ?)"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);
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
    let prepared = session
        .prepare(format!(
            "UPDATE {metadata_keyspace}.migrations SET checksum = ? WHERE ks = ? AND name = ?"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);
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
/// Returns `Err` if the SELECT query fails or an applied record has no checksum.
pub async fn fetch_migration_state(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
) -> Result<Option<MigrationRecord>, MigrationError> {
    let prepared = session
        .prepare(format!(
            "SELECT checksum, status FROM {metadata_keyspace}.migrations WHERE ks = ? AND name = ?"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);

    let result = session.execute(&prepared, (keyspace, tag)).await?;
    let maybe_row = result
        .into_rows_result()?
        .maybe_first_row::<(Option<String>, Option<String>)>()?;

    maybe_row
        .map(|(checksum, status)| {
            if status.as_deref() == Some("APPLIED") {
                checksum.map(|c| MigrationRecord::Applied { checksum: c }).ok_or_else(|| {
                    MigrationError::InvalidMigrationData(format!("applied migration '{tag}' has no checksum"))
                })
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
    let prepared = session
        .prepare(format!(
            "INSERT INTO {metadata_keyspace}.migrations (ks, name, checksum, status, applied_at)
             VALUES (?, ?, ?, 'FAILED', toTimestamp(now()))"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);
    session.execute(&prepared, (keyspace, tag, checksum)).await?;
    Ok(())
}

/// Records the current structure of `keyspace` as the expected schema.
///
/// The write is conditional on `lock_uuid` still holding the migration lock, so only the
/// lock holder can record a schema version.
///
/// # Errors
///
/// Returns `Err(LockExpired)` if the lock is no longer held by `lock_uuid`, or `Err` if
/// capturing the current schema or the LWT query fails.
pub async fn update_migration_metadata(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    lock_uuid: Uuid,
) -> Result<(), MigrationError> {
    let current = current_schema_snapshot(session, keyspace).await?;

    let prepared = session
        .prepare(format!(
            "UPDATE {metadata_keyspace}.migrations_metadata SET schema_version = ?, schema_snapshot = ? \
             WHERE ks = ? IF locked_by = ?"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);

    let result = session.execute(&prepared, (current.version, &current.json, keyspace, lock_uuid)).await?;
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
    let prepared = session
        .prepare(format!("DELETE FROM {metadata_keyspace}.migrations WHERE ks = ? AND name = ?"))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);
    session.execute(&prepared, (keyspace, tag)).await?;
    Ok(())
}

/// Returns the set of migration tags recorded for `keyspace`, whatever their status.
///
/// # Errors
///
/// Returns `Err` if the SELECT query fails.
pub async fn get_executed_migrations(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<HashSet<String>, MigrationError> {
    let prepared = session
        .prepare(format!("SELECT name FROM {metadata_keyspace}.migrations WHERE ks = ?"))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);

    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut migrations = HashSet::new();
    for row in result.into_rows_result()?.rows::<(String,)>()? {
        let (name,) = row?;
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
    let prepared = session
        .prepare(format!(
            "UPDATE {metadata_keyspace}.migrations_metadata USING TTL {schema_lock_ttl}
             SET locked_by = ?, locked_by_host = ?, locked_at = toTimestamp(now())
             WHERE ks = ? IF locked_by = NULL"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);

    let result = session.execute(&prepared, (lock_uuid, &lock_holder, keyspace)).await?;
    let applied = lwt_applied(&result.into_rows_result()?)?;
    Ok(applied.then_some(lock_uuid))
}

/// Describes who holds the migration lock for `keyspace`, e.g. `"web-1:4242, locked 12s ago"`.
///
/// Returns `None` if the lock is free or its holder is unknown.
///
/// # Errors
///
/// Returns `Err` if the SELECT query fails.
pub async fn describe_lock_holder(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<Option<String>, MigrationError> {
    let prepared = session
        .prepare(format!(
            "SELECT locked_by_host, locked_at FROM {metadata_keyspace}.migrations_metadata WHERE ks = ?"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);

    let result = session.execute(&prepared, (keyspace,)).await?;
    let row = result
        .into_rows_result()?
        .maybe_first_row::<(Option<String>, Option<CqlTimestamp>)>()?;
    let Some((Some(host), locked_at)) = row else {
        return Ok(None);
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    Ok(Some(match locked_at {
        Some(CqlTimestamp(at_ms)) => format!("{host}, locked {}s ago", (now_ms - at_ms).max(0) / 1000),
        None => host,
    }))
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
    let prepared = session
        .prepare(format!(
            "UPDATE {metadata_keyspace}.migrations_metadata
             SET locked_by = NULL, locked_by_host = NULL, locked_at = NULL WHERE ks = ? IF locked_by = ?"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);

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
    applied.ok_or_else(|| MigrationError::InvalidMigrationData("lightweight transaction returned no result row".to_owned()))
}
