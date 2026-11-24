use crate::metadata;
use crate::metadata::migration_errors::MigrationError;
use crate::metadata::METADATA_KEYSPACE;
use crate::scylla_session_wrapper::Session;
use scylla::statement::Consistency::Quorum;

pub async fn execute(session: &Session, keyspace: &str) -> Result<(), MigrationError> {
    create_keyspace(session, keyspace).await?;
    create_keyspace(session, METADATA_KEYSPACE).await?;

    session.use_keyspace(keyspace, false).await?;

    let create_migrations = session
        .prepare(format!(
            "CREATE TABLE IF NOT EXISTS {METADATA_KEYSPACE}.migrations (
                name text,
                PRIMARY KEY (name)
            );"
        ))
        .await?;
    session.execute(&create_migrations, ()).await?;

    let create_metadata = session
        .prepare(format!(
            "CREATE TABLE IF NOT EXISTS {METADATA_KEYSPACE}.migrations_metadata (
                id            int,
                schema_version uuid,
                locked_by     uuid,
                PRIMARY KEY (id)
            );"
        ))
        .await?;
    session.execute(&create_metadata, ()).await?;

    let mut seed_metadata = session
        .prepare(format!(
            "INSERT INTO {METADATA_KEYSPACE}.migrations_metadata (id, schema_version)
             VALUES (?, ?) IF NOT EXISTS;"
        ))
        .await?;
    seed_metadata.set_consistency(Quorum);

    let schema_version = metadata::common::compute_current_schema_uuid(session, keyspace).await?;
    session.execute(&seed_metadata, (0, schema_version)).await?;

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
