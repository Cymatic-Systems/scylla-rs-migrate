use std::collections::BTreeMap;

use crate::metadata;
use crate::metadata::common::with_metadata_consistency;
use crate::metadata::migration_errors::MigrationError;
use crate::metadata::schema_utils;
use crate::scylla_session_wrapper::Session;

/// Current version of the library's own metadata schema.
///
/// Bump this and add a corresponding arm to [`apply_metadata_schema_step`] whenever a new
/// column or table is added to the metadata keyspace.
const METADATA_SCHEMA_VERSION: i32 = 1;

/// Prepares the metadata keyspace and tables for managing `keyspace`, and switches `session`
/// to `keyspace`.
///
/// `keyspace` must already exist: the library never creates the application keyspace, so
/// its replication is always chosen deliberately. If `metadata_keyspace` does not exist, it
/// is created with the same replication as `keyspace` (and, on ScyllaDB, with tablets
/// disabled, because the migration lock needs lightweight transactions); create it
/// beforehand to choose different settings.
///
/// Idempotent: safe to call on an already-initialized database.
///
/// # Errors
///
/// Returns `Err(InvalidKeyspaceName)` for an invalid name, `Err(KeyspaceNotFound)` if
/// `keyspace` does not exist, or `Err` if any keyspace or table creation query fails.
pub async fn execute(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    metadata::validate_keyspaces(keyspace, metadata_keyspace)?;

    let replication = schema_utils::query_keyspace_replication(session, keyspace).await?;
    create_metadata_keyspace(session, metadata_keyspace, &replication).await?;

    session.use_keyspace(keyspace, false).await?;

    create_migrations_table(session, metadata_keyspace).await?;
    create_migrations_metadata_table(session, metadata_keyspace).await?;
    create_library_version_table(session, metadata_keyspace).await?;
    upgrade_metadata_schema(session, metadata_keyspace).await?;

    seed_keyspace_metadata(session, keyspace, metadata_keyspace).await?;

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
        _ => Err(MigrationError::InvalidMigrationData(format!(
            "no upgrade step defined for metadata schema version {version}"
        ))),
    }
}

async fn read_metadata_schema_version(
    session: &Session,
    metadata_keyspace: &str,
) -> Result<i32, MigrationError> {
    let prepared = session
        .prepare(format!(
            "SELECT scylla_rs_migrate_metadata_version FROM {metadata_keyspace}.library_version
             WHERE singleton = true"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);

    let result = session.execute(&prepared, ()).await?;
    let row = result
        .into_rows_result()?
        .maybe_first_row::<(i32,)>()?;

    Ok(row.map_or(0, |(v,)| v))
}

async fn write_metadata_schema_version(
    session: &Session,
    metadata_keyspace: &str,
    version: i32,
) -> Result<(), MigrationError> {
    let prepared = session
        .prepare(format!(
            "UPDATE {metadata_keyspace}.library_version
             SET scylla_rs_migrate_metadata_version = ? WHERE singleton = true"
        ))
        .await?;
    let prepared = with_metadata_consistency(session, prepared);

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
                    ks              text,
                    schema_version  uuid,
                    schema_snapshot text,
                    locked_by       uuid,
                    locked_by_host  text,
                    locked_at       timestamp,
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
    let seed = session
        .prepare(format!(
            "INSERT INTO {metadata_keyspace}.library_version
             (singleton, scylla_rs_migrate_metadata_version)
             VALUES (true, 0) IF NOT EXISTS"
        ))
        .await?;
    let seed = with_metadata_consistency(session, seed);
    session.execute(&seed, ()).await?;

    Ok(())
}

async fn seed_keyspace_metadata(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    let seed = session
        .prepare(format!(
            "INSERT INTO {metadata_keyspace}.migrations_metadata (ks, schema_version, schema_snapshot)
             VALUES (?, ?, ?) IF NOT EXISTS;"
        ))
        .await?;
    let seed = with_metadata_consistency(session, seed);

    let snapshot = metadata::common::current_schema_snapshot(session, keyspace).await?;
    session.execute(&seed, (keyspace, snapshot.version, &snapshot.json)).await?;
    Ok(())
}

async fn create_metadata_keyspace(
    session: &Session,
    metadata_keyspace: &str,
    replication: &BTreeMap<String, String>,
) -> Result<(), MigrationError> {
    // The lock relies on lightweight transactions, which ScyllaDB does not support on
    // tablet-based keyspaces, so the metadata keyspace always uses vnodes there.
    let tablets = if supports_tablets(session).await? { " AND tablets = {'enabled': false}" } else { "" };
    session
        .query_unpaged(
            format!(
                "CREATE KEYSPACE IF NOT EXISTS {metadata_keyspace} WITH replication = {}{tablets};",
                replication_literal(replication)
            ),
            (),
        )
        .await?;
    Ok(())
}

/// Returns `true` if the cluster accepts the `tablets` keyspace option (ScyllaDB with
/// tablets support).
async fn supports_tablets(session: &Session) -> Result<bool, MigrationError> {
    let result = session
        .query_unpaged(
            "SELECT column_name FROM system_schema.columns \
             WHERE keyspace_name = 'system_schema' AND table_name = 'scylla_keyspaces' AND column_name = 'initial_tablets'",
            (),
        )
        .await?;
    Ok(result.into_rows_result()?.maybe_first_row::<(String,)>()?.is_some())
}

/// Renders replication options as a CQL map literal, e.g. `{'class': 'NetworkTopologyStrategy', 'dc1': '3'}`.
fn replication_literal(replication: &BTreeMap<String, String>) -> String {
    let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let entries: Vec<String> = replication.iter().map(|(k, v)| format!("{}: {}", quote(k), quote(v))).collect();
    format!("{{{}}}", entries.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replication_literal_renders_sorted_quoted_map() {
        // Given
        let replication = BTreeMap::from([
            ("dc1".to_owned(), "3".to_owned()),
            ("class".to_owned(), "org.apache.cassandra.locator.NetworkTopologyStrategy".to_owned()),
        ]);

        // When
        let literal = replication_literal(&replication);

        // Then
        assert_eq!(literal, "{'class': 'org.apache.cassandra.locator.NetworkTopologyStrategy', 'dc1': '3'}");
    }

    #[test]
    fn replication_literal_escapes_single_quotes() {
        // Given
        let replication = BTreeMap::from([("dc'1".to_owned(), "3".to_owned())]);

        // When
        let literal = replication_literal(&replication);

        // Then
        assert_eq!(literal, "{'dc''1': '3'}");
    }
}
