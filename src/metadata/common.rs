use std::collections::HashSet;

use crate::metadata::migration_errors::MigrationError;
use crate::metadata::schema_utils::DeterministicDbSchemaData;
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

    // Empty HashMap may as well mean that the client disabled schema fetching in SessionConfig
    if keyspace_info.tables.is_empty() {
        return Err(MigrationError::UnableToGetSchema);
    };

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
    let computed_schema_uuid = schema_version_uuid.into_uuid();

    log::trace!("Computed schema version: {}", computed_schema_uuid);

    Ok(computed_schema_uuid)
}

pub async fn check_schema_consistency(
    session: &Session,
    keyspace: &str,
) -> Result<(), MigrationError> {
    let current_schema_uuid = compute_current_schema_uuid(session, keyspace).await?;
    let prepared = session
        .prepare("SELECT schema_version FROM migrations_metadata")
        .await?;

    let result = session.execute(&prepared, ()).await?;
    let rows = result.rows_or_empty();

    // only use the first row
    if let Some(row) = rows.into_typed::<(Uuid,)>().next() {
        let row_data = row?;
        if row_data.0 == current_schema_uuid {
            return Ok(());
        }
        return Err(MigrationError::SchemaMismatch);
    }
    Err(MigrationError::InvalidMigrationData)
}

pub async fn add_successful_migration(session: &Session, tag: &str) -> Result<(), MigrationError> {
    let prepared = session
        .prepare("INSERT INTO migrations (name) VALUES (?)")
        .await?;
    session.execute(&prepared, (tag,)).await?;

    Ok(())
}

pub async fn update_migration_metadata(
    session: &Session,
    keyspace: &str,
) -> Result<(), MigrationError> {
    let current_schema_uuid = compute_current_schema_uuid(session, keyspace).await?;

    let prepared = session
        .prepare("UPDATE migrations_metadata SET schema_version = ? WHERE id = 0")
        .await?;

    let query_result = session.execute(&prepared, (current_schema_uuid,)).await?;

    query_result.result_not_rows()?;

    Ok(())
}

pub async fn get_executed_migrations(session: &Session) -> Result<HashSet<String>, MigrationError> {
    let mut prepared = session.prepare("SELECT name FROM migrations").await?;
    prepared.set_consistency(Quorum);

    let result = session.execute(&prepared, ()).await?;
    let rows = result.rows.unwrap_or(vec![]);

    let mut migrations: HashSet<String> = HashSet::new();
    for row in rows.into_typed::<(String,)>() {
        let row_data = row?;
        migrations.insert(row_data.0);
    }

    Ok(migrations)
}

/// Places an artificial lock to prevent the database schema from being updated concurrently.
/// If the instance that placed the lock dies, the lock will be automatically removed after
/// `schema_lock_ttl` seconds.
/// Returns the lock UUID on success, or None if a lock already exists
pub async fn lock_schema_updates(
    session: &Session,
    schema_lock_ttl: i64,
) -> Result<Option<Uuid>, MigrationError> {
    let lock_uuid = Uuid::new_v4();

    // todo: spawn a thread/job to refresh schema_lock while the current worker is still updating the schema
    let mut prepared = session
        .prepare(
            // for some reason this parameter cant be passed with "?"
            format!(
                "UPDATE migrations_metadata USING TTL {}
            SET locked_by = ? WHERE id = 0 IF locked_by = NULL",
                schema_lock_ttl
            ),
        )
        .await?;

    prepared.set_consistency(Quorum);

    let query_result = session.execute(&prepared, (lock_uuid,)).await?;

    // fields:
    // [applied]: bool, locked_by: uuid

    let row = query_result.maybe_first_row_typed::<(bool, Option<Uuid>)>()?;
    if let Some((modified, _locked_by)) = row {
        return match modified {
            true => Ok(Some(lock_uuid)),
            false => Ok(None),
        };
    }

    Err(MigrationError::InvalidMigrationData)
}

/// Removes the artificial lock placed to prevent schema updates
pub async fn unlock_schema_updates(
    session: &Session,
    lock_uuid: Uuid,
) -> Result<bool, MigrationError> {
    let mut prepared = session
        .prepare(
            "UPDATE migrations_metadata
            SET locked_by = NULL WHERE id = 0 IF locked_by = ?",
        )
        .await?;

    prepared.set_consistency(Quorum);

    let query_result = session.execute(&prepared, (lock_uuid,)).await?;

    // fields:
    // [applied]: bool, locked_by: uuid

    let row = query_result.maybe_first_row_typed::<(bool, Option<Uuid>)>()?;
    if let Some((modified, _locked_by)) = row {
        return Ok(modified);
    }

    Err(MigrationError::InvalidMigrationData)
}
