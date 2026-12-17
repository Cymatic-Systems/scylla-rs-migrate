use crate::metadata;
use crate::metadata::migration_errors::MigrationError;
use crate::scylla_session_wrapper::Session;
use scylla::statement::Statement;

/// Current version of the library's own metadata schema.
///
/// Bump this and add a corresponding arm to [`apply_metadata_schema_step`] whenever a new
/// column or table is added to the metadata keyspace.
const METADATA_SCHEMA_VERSION: i32 = 1;

/// Creates the metadata keyspace, the user `keyspace`, and all required tracking tables,
/// then upgrades the library's own metadata schema if it is behind the current version.
///
/// Idempotent: safe to call on an already-initialized database.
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

    create_migrations_table(session, metadata_keyspace).await?;
    create_migrations_metadata_table(session, metadata_keyspace).await?;
    create_library_version_table(session, metadata_keyspace).await?;

    seed_keyspace_metadata(session, keyspace, metadata_keyspace).await?;
    upgrade_metadata_schema(session, metadata_keyspace).await?;

    Ok(())
}

/// Checks the stored metadata schema version and runs any upgrade steps needed to bring
/// it up to [`METADATA_SCHEMA_VERSION`].
async fn upgrade_metadata_schema(
    session: &Session,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    let stored = read_metadata_schema_version(session, metadata_keyspace).await?;

    if stored > METADATA_SCHEMA_VERSION {
        return Err(MigrationError::MetadataSchemaVersionTooNew {
            stored,
            supported: METADATA_SCHEMA_VERSION,
        });
    }

    if stored == METADATA_SCHEMA_VERSION {
        return Ok(());
    }

    for version in (stored + 1)..=METADATA_SCHEMA_VERSION {
        apply_metadata_schema_step(session, metadata_keyspace, version).await?;
    }

    write_metadata_schema_version(session, metadata_keyspace, METADATA_SCHEMA_VERSION).await
}

/// Applies a single metadata schema upgrade step.
///
/// # Adding a new version
///
/// 1. Bump `METADATA_SCHEMA_VERSION`.
/// 2. Add the new columns to the relevant `CREATE TABLE IF NOT EXISTS` statement above
///    (handles fresh installs).
/// 3. Add a new arm here with the corresponding `ALTER TABLE` statements (handles existing
///    installs). Guard each `ALTER TABLE` with a `column_exists` check to be safe against
///    concurrent startups.
async fn apply_metadata_schema_step(
    _session: &Session,
    _metadata_keyspace: &str,
    version: i32,
) -> Result<(), MigrationError> {
    match version {
        1 => Ok(()), // Initial schema: CREATE TABLE IF NOT EXISTS handles everything.
        _ => Ok(()),
    }
}

async fn read_metadata_schema_version(
    session: &Session,
    metadata_keyspace: &str,
) -> Result<i32, MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "SELECT scylla_rs_migrate_metadata_version FROM {metadata_keyspace}.library_version
             WHERE singleton = true"
        ))
        .await?;
    prepared.set_consistency(crate::metadata::METADATA_CONSISTENCY);

    let result = session.execute(&prepared, ()).await?;
    let row = result
        .into_rows_result()?
        .maybe_first_row::<(i32,)>()?;

    Ok(row.map(|(v,)| v).unwrap_or(0))
}

async fn write_metadata_schema_version(
    session: &Session,
    metadata_keyspace: &str,
    version: i32,
) -> Result<(), MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "UPDATE {metadata_keyspace}.library_version
             SET scylla_rs_migrate_metadata_version = ? WHERE singleton = true"
        ))
        .await?;
    prepared.set_consistency(crate::metadata::METADATA_CONSISTENCY);

    session.execute(&prepared, (version,)).await?;
    Ok(())
}

async fn create_migrations_table(
    session: &Session,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    session
        .query_unpaged(
            format!(
                "CREATE TABLE IF NOT EXISTS {metadata_keyspace}.migrations (
                    ks              text,
                    name            text,
                    checksum        text,
                    status          text,
                    applied_at      timestamp,
                    schema_snapshot uuid,
                    PRIMARY KEY (ks, name)
                );"
            ),
            (),
        )
        .await?;
    Ok(())
}

async fn create_migrations_metadata_table(
    session: &Session,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    session
        .query_unpaged(
            format!(
                "CREATE TABLE IF NOT EXISTS {metadata_keyspace}.migrations_metadata (
                    ks             text,
                    schema_version uuid,
                    locked_by      uuid,
                    locked_by_host text,
                    locked_at      timestamp,
                    PRIMARY KEY (ks)
                );"
            ),
            (),
        )
        .await?;
    Ok(())
}

async fn create_library_version_table(
    session: &Session,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    session
        .query_unpaged(
            format!(
                "CREATE TABLE IF NOT EXISTS {metadata_keyspace}.library_version (
                    singleton                          boolean PRIMARY KEY,
                    scylla_rs_migrate_metadata_version int
                );"
            ),
            (),
        )
        .await?;

    // Seed at version 0; upgrade_metadata_schema will advance it to METADATA_SCHEMA_VERSION.
    let mut seed = Statement::new(format!(
        "INSERT INTO {metadata_keyspace}.library_version
         (singleton, scylla_rs_migrate_metadata_version)
         VALUES (true, 0) IF NOT EXISTS"
    ));
    seed.set_consistency(crate::metadata::METADATA_CONSISTENCY);
    session.query_unpaged(seed, ()).await?;

    Ok(())
}

async fn seed_keyspace_metadata(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    let mut seed = session
        .prepare(format!(
            "INSERT INTO {metadata_keyspace}.migrations_metadata (ks, schema_version)
             VALUES (?, ?) IF NOT EXISTS;"
        ))
        .await?;
    seed.set_consistency(crate::metadata::METADATA_CONSISTENCY);

    let schema_version = metadata::common::compute_current_schema_uuid(session, keyspace).await?;
    session.execute(&seed, (keyspace, schema_version)).await?;
    Ok(())
}

async fn create_keyspace(session: &Session, name: &str) -> Result<(), MigrationError> {
    session
        .query_unpaged(
            format!(
                "CREATE KEYSPACE IF NOT EXISTS {name} WITH replication = {{
                    'class': 'SimpleStrategy',
                    'replication_factor': 1
                }};"
            ),
            (),
        )
        .await?;
    Ok(())
}
