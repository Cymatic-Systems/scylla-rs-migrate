use crate::metadata;
use crate::metadata::migration_errors::MigrationError;
use crate::scylla_session_wrapper::Session;
use scylla::statement::Consistency::Quorum;

pub async fn execute(session: &Session, keyspace: &str) -> Result<(), MigrationError> {
    // TODO: allow using different replication factor to benefit from cassandra's decentralization

    // keyspace name cannot be bound, otherwise this error happens:
    // "Bind variables cannot be used for keyspace names"
    let prepared_keyspace_creation = session
        .prepare(
            "CREATE KEYSPACE IF NOT EXISTS ? WITH replication = {
                'class': 'SimpleStrategy',
                'replication_factor' : 1
            };"
            .replace('?', keyspace),
        )
        .await?;
    session.execute(&prepared_keyspace_creation, ()).await?;

    session.use_keyspace(keyspace, false).await?;

    let prepared_create_migrations_table = session
        .prepare(
            "CREATE TABLE IF NOT EXISTS migrations
            (
                name                text,
                primary key ( name )
            );",
        )
        .await?;
    session
        .execute(&prepared_create_migrations_table, ())
        .await?;

    let prepared_create_metadata_table = session
        .prepare(
            "CREATE TABLE IF NOT EXISTS migrations_metadata
            (
                id                  int,
                schema_version      uuid,
                locked_by           uuid,
                primary key ( id )
            );",
        )
        .await?;
    session.execute(&prepared_create_metadata_table, ()).await?;

    // should only be executed once
    let mut prepared_add_migration_metadata = session
        .prepare(
            "INSERT INTO migrations_metadata (id, schema_version)
             VALUES (?, ?)
             IF NOT EXISTS;",
        )
        .await?;

    prepared_add_migration_metadata.set_consistency(Quorum);

    let schema_version = metadata::common::compute_current_schema_uuid(session, keyspace).await?;
    session
        .execute(&prepared_add_migration_metadata, (0, schema_version))
        .await?;

    Ok(())
}
