use crate::metadata::validate_keyspaces;
use crate::{migration, metadata, scylla_session_wrapper::Session, MetadataConsistency, MigrationError, METADATA_KEYSPACE};
use clap::Args;
use scylla::client::session_builder::SessionBuilder;
use scylla::value::CqlTimestamp;

/// Connection and operation settings for the migration CLI.
///
/// Populate from environment variables or command-line flags and pass to
/// [`connect`], [`run`], [`run_partial`], or [`rollback`].
#[derive(Args, Debug, Clone)]
pub struct Config {
    #[arg(long, env = "SCYLLA_URI", default_value = "localhost:9042")]
    pub uri: String,

    #[arg(long, env = "SCYLLA_KEYSPACE")]
    pub keyspace: String,

    #[arg(long, env = "SCYLLA_USER")]
    pub user: Option<String>,

    #[arg(long, env = "SCYLLA_PASSWORD")]
    pub password: Option<String>,

    /// Lock TTL in seconds: how long the migration lock survives a crashed holder.
    #[arg(long, env = "SCYLLA_LOCK_TIMEOUT_SECS", default_value = "300")]
    pub lock_timeout_secs: i64,

    /// Keyspace used to store migration metadata (default: `scylla_rs_migrate`).
    /// Override to isolate metadata for this project on a shared cluster.
    /// Use 1 to 48 lowercase ASCII letters, digits and underscores, starting with a letter.
    #[arg(long, env = "SCYLLA_METADATA_KEYSPACE", default_value = METADATA_KEYSPACE)]
    pub metadata_keyspace: String,

    /// Consistency for the migration metadata tables and the migration lock. Use
    /// `local-quorum` only if every instance that runs migrations is in the same datacenter.
    #[arg(long, env = "SCYLLA_METADATA_CONSISTENCY", value_enum, default_value_t = MetadataConsistency::Quorum)]
    pub metadata_consistency: MetadataConsistency,
}

/// Opens a [`Session`] to the cluster described by `config`.
///
/// Authenticates with `config.user` and `config.password` when both are `Some`.
/// Otherwise, connects without credentials. The session uses `config.metadata_consistency`
/// for the migration metadata.
///
/// # Errors
///
/// Returns `Err` if the driver cannot connect to any node at `config.uri`.
pub async fn connect(config: &Config) -> Result<Session, MigrationError> {
    let builder = SessionBuilder::new().known_nodes([&config.uri]);
    let session = match (&config.user, &config.password) {
        (Some(u), Some(p)) => builder.user(u, p).build().await?,
        _ => builder.build().await?,
    };
    Ok(Session::new(session).with_metadata_consistency(config.metadata_consistency))
}

/// Environment variable through which `scylla-rs-migrate run --limit N` asks the migration
/// binary to apply at most `N` pending migrations. Read by [`dispatch`].
pub const MIGRATE_LIMIT_ENV: &str = "SCYLLA_MIGRATE_LIMIT";

/// Environment variable through which `scylla-rs-migrate rollback --count N` asks the
/// migration binary to roll back the last `N` applied migrations. Read by [`dispatch`].
pub const ROLLBACK_COUNT_ENV: &str = "SCYLLA_ROLLBACK_COUNT";

/// Runs all pending migrations inside a distributed schema lock.
///
/// Opens a session via [`connect`], then delegates to [`migrate`][crate::migrate].
/// Pass the generated `migrate_all` function from your migrations module.
///
/// # Errors
///
/// Returns `Err` if connection, setup, locking, or any migration fails.
pub async fn run<F>(config: Config, migrate_all: F) -> Result<(), MigrationError>
where
    F: AsyncFnOnce(&Session, &str, &str) -> Result<(), MigrationError>,
{
    let session = connect(&config).await?;
    migration::migrate(
        &session,
        &config.keyspace,
        config.lock_timeout_secs,
        &config.metadata_keyspace,
        |s, ks, mks| migrate_all(s, ks, mks),
    )
    .await
}

/// Applies at most `count` pending migrations inside a distributed schema lock.
///
/// Pass the generated `migrate_up` function as `migrate_up_fn`. It is produced alongside
/// `migrate_all` by [`define_migrations!`][crate::define_migrations].
///
/// # Errors
///
/// Returns `Err` if connection, setup, locking, or any migration fails.
pub async fn run_partial<F>(config: Config, count: usize, migrate_up_fn: F) -> Result<(), MigrationError>
where
    F: AsyncFnOnce(&Session, &str, &str, usize) -> Result<(), MigrationError>,
{
    let session = connect(&config).await?;
    migration::migrate_partial(
        &session,
        &config.keyspace,
        config.lock_timeout_secs,
        &config.metadata_keyspace,
        count,
        |s, ks, mks, n| migrate_up_fn(s, ks, mks, n),
    )
    .await
}

/// Rolls back the last `count` applied migrations inside a distributed schema lock.
///
/// Pass the generated `migrate_down` function as `migrate_down_fn`. It is produced alongside
/// `migrate_all` by [`define_migrations!`][crate::define_migrations].
///
/// # Errors
///
/// Returns `Err` if connection, locking, or any rollback fails.
pub async fn rollback<F>(config: Config, count: usize, migrate_down_fn: F) -> Result<(), MigrationError>
where
    F: AsyncFnOnce(&Session, &str, &str, usize) -> Result<(), MigrationError>,
{
    let session = connect(&config).await?;
    migration::rollback(
        &session,
        &config.keyspace,
        config.lock_timeout_secs,
        &config.metadata_keyspace,
        count,
        |s, ks, mks, n| migrate_down_fn(s, ks, mks, n),
    )
    .await
}

/// What a migration binary was asked to do by the `scylla-rs-migrate` CLI tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    All,
    Up(usize),
    Down(usize),
}

fn parse_count(name: &'static str, value: Option<String>) -> Result<Option<usize>, MigrationError> {
    value
        .map(|v| {
            v.trim()
                .parse::<usize>()
                .map_err(|_| MigrationError::InvalidEnvironmentVariable { name, value: v })
        })
        .transpose()
}

fn parse_mode(limit: Option<String>, rollback_count: Option<String>) -> Result<Mode, MigrationError> {
    let limit = parse_count(MIGRATE_LIMIT_ENV, limit)?;
    let rollback_count = parse_count(ROLLBACK_COUNT_ENV, rollback_count)?;
    match (limit, rollback_count) {
        (None, None) => Ok(Mode::All),
        (Some(n), None) => Ok(Mode::Up(n)),
        (None, Some(n)) => Ok(Mode::Down(n)),
        (Some(_), Some(n)) => Err(MigrationError::InvalidEnvironmentVariable {
            name: ROLLBACK_COUNT_ENV,
            value: format!("{n} (cannot be combined with {MIGRATE_LIMIT_ENV})"),
        }),
    }
}

/// Entry point for a migration binary driven by the `scylla-rs-migrate` CLI tool.
///
/// Calls [`run`], [`run_partial`] or [`rollback`] depending on which of
/// [`MIGRATE_LIMIT_ENV`] / [`ROLLBACK_COUNT_ENV`] the CLI tool set, so
/// `scylla-rs-migrate run`, `run --limit N` and `rollback --count N` all work against the
/// same binary. Pass the three functions generated by
/// [`define_migrations!`][crate::define_migrations]:
///
/// ```rust,no_run
/// # use scylla_rs_migrate::{cli::{self, Config}, MigrationError};
/// # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
/// # async fn run(config: Config) -> Result<(), MigrationError> {
/// cli::dispatch(config, migrations::migrate_all, migrations::migrate_up, migrations::migrate_down).await
/// # }
/// # fn main() {}
/// ```
///
/// # Errors
///
/// Returns `Err(InvalidEnvironmentVariable)` if either variable is not a non-negative
/// integer or both are set, and otherwise any error from the selected operation.
pub async fn dispatch<A, U, D>(
    config: Config,
    migrate_all: A,
    migrate_up: U,
    migrate_down: D,
) -> Result<(), MigrationError>
where
    A: AsyncFnOnce(&Session, &str, &str) -> Result<(), MigrationError>,
    U: AsyncFnOnce(&Session, &str, &str, usize) -> Result<(), MigrationError>,
    D: AsyncFnOnce(&Session, &str, &str, usize) -> Result<(), MigrationError>,
{
    match parse_mode(std::env::var(MIGRATE_LIMIT_ENV).ok(), std::env::var(ROLLBACK_COUNT_ENV).ok())? {
        Mode::All => run(config, migrate_all).await,
        Mode::Up(n) => run_partial(config, n, migrate_up).await,
        Mode::Down(n) => rollback(config, n, migrate_down).await,
    }
}

/// Outcome of a [`baseline`] call.
pub struct BaselineReport {
    /// Number of migrations recorded for the first time.
    pub baselined: usize,
    /// Number of migrations already applied that were left untouched.
    pub skipped: usize,
}

/// Records each unrecorded migration in `migrations` as applied without running its `up` fn.
///
/// Already-applied migrations are skipped and counted in [`BaselineReport::skipped`].
///
/// # Errors
///
/// Returns `Err(InvalidKeyspaceName)` for an invalid keyspace name,
/// `Err(PreviouslyFailedMigration)` if a migration is recorded as `FAILED`, or `Err` if any
/// database operation fails.
pub async fn baseline(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    migrations: &[(&str, &str)],
) -> Result<BaselineReport, MigrationError> {
    validate_keyspaces(keyspace, metadata_keyspace)?;
    let mut baselined = 0usize;
    let mut skipped = 0usize;
    for &(tag, source) in migrations {
        let state = metadata::common::fetch_migration_state(session, keyspace, metadata_keyspace, tag).await?;
        if matches!(state, Some(metadata::common::MigrationRecord::Applied { .. })) {
            skipped += 1;
        } else {
            crate::baseline_migration(session, keyspace, metadata_keyspace, tag, source).await?;
            baselined += 1;
        }
    }
    Ok(BaselineReport { baselined, skipped })
}

/// A single row returned by [`status`].
pub struct StatusRow {
    /// Migration tag (name).
    pub name: String,
    /// `"APPLIED"`, `"FAILED"`, or `"UNKNOWN"`.
    pub status: String,
    /// When the migration was recorded, if known.
    pub applied_at: Option<CqlTimestamp>,
}

/// Outcome of a [`status`] call.
pub struct StatusReport {
    /// All migration records for `keyspace`, sorted by name.
    pub records: Vec<StatusRow>,
    /// Number of rows with `status = "APPLIED"`.
    pub applied_count: usize,
    /// Number of rows with `status = "FAILED"`.
    pub failed_count: usize,
}

/// Queries the migration records for `keyspace` and returns them sorted by name.
///
/// # Errors
///
/// Returns `Err(InvalidKeyspaceName)` for an invalid keyspace name, or `Err` if the query
/// fails or rows cannot be deserialised.
pub async fn status(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<StatusReport, MigrationError> {
    validate_keyspaces(keyspace, metadata_keyspace)?;
    let prepared = session
        .prepare(format!(
            "SELECT name, status, applied_at FROM {metadata_keyspace}.migrations WHERE ks = ?"
        ))
        .await?;
    let prepared = metadata::common::with_metadata_consistency(session, prepared);

    let result = session.execute(&prepared, (keyspace,)).await?;
    let rows_result = result.into_rows_result()?;

    let mut records = rows_result
        .rows::<(String, Option<String>, Option<CqlTimestamp>)>()?
        .map(|row| {
            row.map(|(name, s, applied_at)| StatusRow {
                name,
                status: s.unwrap_or_else(|| "UNKNOWN".to_owned()),
                applied_at,
            })
        })
        .collect::<Result<Vec<StatusRow>, _>>()?;

    records.sort_by(|a, b| a.name.cmp(&b.name));

    let applied_count = records.iter().filter(|r| r.status == "APPLIED").count();
    let failed_count = records.iter().filter(|r| r.status == "FAILED").count();

    Ok(StatusReport { records, applied_count, failed_count })
}

/// Outcome of a [`revalidate_all`] call.
pub struct RevalidateAllReport {
    /// Number of migrations whose stored checksum was updated.
    pub revalidated: usize,
    /// Number of migrations that were not yet applied and therefore skipped.
    pub skipped: usize,
}

/// Updates stored checksums for all migrations in `migrations` that have already been applied.
///
/// Migrations not yet recorded in the database are silently skipped and counted in
/// [`RevalidateAllReport::skipped`].
///
/// # Errors
///
/// Returns `Err(InvalidKeyspaceName)` for an invalid keyspace name,
/// `Err(PreviouslyFailedMigration)` if a migration is recorded as `FAILED`, or `Err` if any
/// database operation fails for an unexpected reason.
pub async fn revalidate_all(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    migrations: &[(&str, &str)],
) -> Result<RevalidateAllReport, MigrationError> {
    let mut revalidated = 0usize;
    let mut skipped = 0usize;
    for &(tag, source) in migrations {
        match crate::revalidate_migration(session, keyspace, metadata_keyspace, tag, source).await {
            Ok(()) => revalidated += 1,
            Err(MigrationError::MigrationNotFound(_)) => skipped += 1,
            Err(e) => return Err(e),
        }
    }
    Ok(RevalidateAllReport { revalidated, skipped })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mode_defaults_to_all() {
        assert_eq!(parse_mode(None, None).expect("valid"), Mode::All);
    }

    #[test]
    fn parse_mode_reads_limit_and_rollback() {
        assert_eq!(parse_mode(Some("3".into()), None).expect("valid"), Mode::Up(3));
        assert_eq!(parse_mode(None, Some(" 2 ".into())).expect("valid"), Mode::Down(2));
    }

    #[test]
    fn parse_mode_rejects_garbage_and_conflicts() {
        assert!(matches!(
            parse_mode(Some("x".into()), None),
            Err(MigrationError::InvalidEnvironmentVariable { name: MIGRATE_LIMIT_ENV, .. })
        ));
        assert!(matches!(
            parse_mode(None, Some("-1".into())),
            Err(MigrationError::InvalidEnvironmentVariable { name: ROLLBACK_COUNT_ENV, .. })
        ));
        assert!(parse_mode(Some("1".into()), Some("1".into())).is_err());
    }
}
