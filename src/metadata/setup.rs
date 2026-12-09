use crate::metadata;
use crate::metadata::migration_errors::MigrationError;
use crate::scylla_session_wrapper::Session;
use scylla::statement::Consistency::Quorum;

/// Creates the metadata keyspace, the user `keyspace`, and all required tracking tables.
///
/// Idempotent: Safe to call on an already-initialized database.
///
/// # Errors
///
/// Returns `Err` if any keyspace or table creation query fails.
pub async fn execute(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    create_keyspace(session, keyspace).await?;
    create_keyspace(session, metadata_keyspace).await?;

    session.use_keyspace(keyspace, false).await?;

    // keyspace-scoped migration log
    let create_migrations = session
        .prepare(format!(
            "CREATE TABLE IF NOT EXISTS {metadata_keyspace}.migrations (
                ks         text,
                name       text,
                checksum   text,
                status   text,
                applied_at timestamp,
                PRIMARY KEY (ks, name)
            );"
        ))
        .await?;
    session.execute(&create_migrations, ()).await?;

    // Add columns to tables created before they were introduced; silently ignore if already present
    session
        .query_unpaged(
            format!("ALTER TABLE {metadata_keyspace}.migrations ADD checksum text"),
            (),
        )
        .await
        .ok();
    session
        .query_unpaged(
            format!("ALTER TABLE {metadata_keyspace}.migrations ADD applied_at timestamp"),
            (),
        )
        .await
        .ok();
    session
        .query_unpaged(
            format!("ALTER TABLE {metadata_keyspace}.migrations ADD status text"),
            (),
        )
        .await
        .ok();

    // keyspace-scoped schema version + lock
    let create_metadata = session
        .prepare(format!(
            "CREATE TABLE IF NOT EXISTS {metadata_keyspace}.migrations_metadata (
                ks             text,
                schema_version uuid,
                locked_by      uuid,
                PRIMARY KEY (ks)
            );"
        ))
        .await?;
    session.execute(&create_metadata, ()).await?;

    let mut seed_metadata = session
        .prepare(format!(
            "INSERT INTO {metadata_keyspace}.migrations_metadata (ks, schema_version)
             VALUES (?, ?) IF NOT EXISTS;"
        ))
        .await?;
    seed_metadata.set_consistency(Quorum);

    let schema_version = metadata::common::compute_current_schema_uuid(session, keyspace).await?;
    session
        .execute(&seed_metadata, (keyspace, schema_version))
        .await?;

    Ok(())
}

async fn create_keyspace(session: &Session, name: &str) -> Result<(), MigrationError> {
    // Keyspace names cannot be bound as query parameters
    let stmt = session
        .prepare(format!(
            "CREATE KEYSPACE IF NOT EXISTS {name} WITH replication = {{
                'class': 'SimpleStrategy',
                'replication_factor': 1
            }};"
        ))
        .await?;
    session.execute(&stmt, ()).await?;
    Ok(())
}
