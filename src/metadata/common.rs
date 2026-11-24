use std::collections::HashSet;

use crate::metadata::migration_errors::MigrationError;
use crate::metadata::schema_utils::DeterministicDbSchemaData;
use crate::metadata::METADATA_KEYSPACE;
use crate::scylla_session_wrapper::Session;
use scylla::statement::Consistency::Quorum;
use scylla::IntoTypedRows;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub async fn compute_current_schema_uuid(
    session: &Session,
    keyspace: &str,
) -> Result<Uuid, MigrationError> {
    session.refresh_metadata().await?;

    let cluster_data = &session.get_cluster_data();
    let keyspace_info = cluster_data
        .get_keyspace_info()
        .get(keyspace)
        .ok_or(MigrationError::KeyspaceNotFound)?;

    let schema_json = serde_json::to_string_pretty(&DeterministicDbSchemaData::from(keyspace_info))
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

pub async fn check_schema_consistency(
    session: &Session,
    keyspace: &str,
) -> Result<(), MigrationError> {
    let current = compute_current_schema_uuid(session, keyspace).await?;

    let prepared = session
        .prepare(format!(
            "SELECT schema_version FROM {METADATA_KEYSPACE}.migrations_metadata"
        ))
        .await?;
    let result = session.execute(&prepared, ()).await?;

    if let Some(row) = result.rows_or_empty().into_typed::<(Uuid,)>().next() {
        let (stored,) = row?;
        return if stored == current {
            Ok(())
        } else {
            Err(MigrationError::SchemaMismatch)
        };
    }
    Err(MigrationError::InvalidMigrationData)
}

pub async fn add_successful_migration(session: &Session, tag: &str) -> Result<(), MigrationError> {
    let prepared = session
        .prepare(format!(
            "INSERT INTO {METADATA_KEYSPACE}.migrations (name) VALUES (?)"
        ))
        .await?;
    session.execute(&prepared, (tag,)).await?;
    Ok(())
}

pub async fn update_migration_metadata(
    session: &Session,
    keyspace: &str,
) -> Result<(), MigrationError> {
    let current = compute_current_schema_uuid(session, keyspace).await?;

    let prepared = session
        .prepare(format!(
            "UPDATE {METADATA_KEYSPACE}.migrations_metadata SET schema_version = ? WHERE id = 0"
        ))
        .await?;
    let result = session.execute(&prepared, (current,)).await?;
    result.result_not_rows()?;
    Ok(())
}

pub async fn get_executed_migrations(session: &Session) -> Result<HashSet<String>, MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "SELECT name FROM {METADATA_KEYSPACE}.migrations"
        ))
        .await?;
    prepared.set_consistency(Quorum);

    let result = session.execute(&prepared, ()).await?;
    let rows = result.rows.unwrap_or(vec![]);

    let mut migrations = HashSet::new();
    for row in rows.into_typed::<(String,)>() {
        migrations.insert(row?.0);
    }
    Ok(migrations)
}

/// Acquires an exclusive schema-update lock via CAS with a TTL.
/// Returns the lock UUID on success, or None if already locked.
pub async fn lock_schema_updates(
    session: &Session,
    schema_lock_ttl: i64,
) -> Result<Option<Uuid>, MigrationError> {
    let lock_uuid = Uuid::new_v4();

    // TTL cannot be passed as a bound parameter in LWT statements
    let mut prepared = session
        .prepare(format!(
            "UPDATE {METADATA_KEYSPACE}.migrations_metadata USING TTL {schema_lock_ttl}
             SET locked_by = ? WHERE id = 0 IF locked_by = NULL"
        ))
        .await?;
    prepared.set_consistency(Quorum);

    let result = session.execute(&prepared, (lock_uuid,)).await?;
    let row = result.maybe_first_row_typed::<(bool, Option<Uuid>)>()?;

    if let Some((applied, _)) = row {
        return Ok(if applied { Some(lock_uuid) } else { None });
    }
    Err(MigrationError::InvalidMigrationData)
}

/// Releases the schema lock.
pub async fn unlock_schema_updates(
    session: &Session,
    lock_uuid: Uuid,
) -> Result<bool, MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "UPDATE {METADATA_KEYSPACE}.migrations_metadata
             SET locked_by = NULL WHERE id = 0 IF locked_by = ?"
        ))
        .await?;
    prepared.set_consistency(Quorum);

    let result = session.execute(&prepared, (lock_uuid,)).await?;
    let row = result.maybe_first_row_typed::<(bool, Option<Uuid>)>()?;

    if let Some((applied, _)) = row {
        return Ok(applied);
    }
    Err(MigrationError::InvalidMigrationData)
}
