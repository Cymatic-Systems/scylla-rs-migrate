use crate::{migration, metadata, scylla_session_wrapper::Session, MigrationError, METADATA_KEYSPACE};
use clap::Args;
use scylla::client::session_builder::SessionBuilder;
use scylla::statement::Consistency::Quorum;
use std::future::Future;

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

    #[arg(long, default_value = "300")]
    pub lock_timeout_secs: i64,

    /// Keyspace used to store migration metadata (default: `scylla_rs_migrate`).
    /// Override to isolate metadata for this project on a shared cluster.
    /// Only ASCII letters, digits, and underscores are allowed.
    #[arg(long, env = "SCYLLA_METADATA_KEYSPACE", default_value = METADATA_KEYSPACE)]
    pub metadata_keyspace: String,
}

/// Opens a [`Session`] to the cluster described by `config`.
///
/// Authenticates with `config.user` and `config.password` when both are `Some`.
/// Otherwise, connects without credentials.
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
    Ok(Session::new(session))
}

/// Runs all pending migrations inside a distributed schema lock.
///
/// Opens a session via [`connect`], then delegates to [`migrate`][crate::migrate].
/// Pass the generated `migrate_all` function from your migrations module.
///
/// # Errors
///
/// Returns `Err` if connection, setup, locking, or any migration fails.
pub async fn run<F, Fut>(config: Config, migrate_all: F) -> Result<(), MigrationError>
where
    F: FnOnce(&Session, &str, &str) -> Fut,
    Fut: Future<Output = Result<(), MigrationError>>,
{
    let session = connect(&config).await?;
    migration::migrate(
        &session,
        &config.keyspace,
        config.lock_timeout_secs,
        &config.metadata_keyspace,
        migrate_all,
    )
    .await
}

/// Applies at most `count` pending migrations inside a distributed schema lock.
///
/// Pass the generated `migrate_up` function as `migrate_up_fn`. It is produced alongside
/// `migrate_all` by [`define_migrations!`][scylla_rs_migrate::define_migrations].
pub async fn run_partial<F, Fut>(config: Config, count: usize, migrate_up_fn: F) -> Result<(), MigrationError>
where
    F: FnOnce(&Session, &str, &str, usize) -> Fut,
    Fut: Future<Output = Result<(), MigrationError>>,
{
    let session = connect(&config).await?;
    migration::migrate_partial(
        &session,
        &config.keyspace,
        config.lock_timeout_secs,
        &config.metadata_keyspace,
        count,
        migrate_up_fn,
    )
    .await
}

/// Rolls back the last `count` applied migrations inside a distributed schema lock.
///
/// Pass the generated `migrate_down` function as `migrate_down_fn`. It is produced alongside
/// `migrate_all` by [`define_migrations!`][scylla_rs_migrate::define_migrations].
pub async fn rollback<F, Fut>(config: Config, count: usize, migrate_down_fn: F) -> Result<(), MigrationError>
where
    F: FnOnce(&Session, &str, &str, usize) -> Fut,
    Fut: Future<Output = Result<(), MigrationError>>,
{
    let session = connect(&config).await?;
    migration::rollback(
        &session,
        &config.keyspace,
        config.lock_timeout_secs,
        &config.metadata_keyspace,
        count,
        migrate_down_fn,
    )
    .await
}

/// Outcome of a [`baseline`] call.
pub struct BaselineReport {
    /// Number of migrations recorded for the first time.
    pub baselined: usize,
    /// Number of migrations already recorded (Applied or Failed) that were left untouched.
    pub skipped: usize,
}

/// Records each unrecorded migration in `migrations` as applied without running its `up` fn.
///
/// Already-recorded migrations (regardless of status) are silently skipped and counted in
/// [`BaselineReport::skipped`].
///
/// # Errors
///
/// Returns `Err` if any database operation fails.
pub async fn baseline(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    migrations: &[(&str, &str)],
) -> Result<BaselineReport, MigrationError> {
    let mut baselined = 0usize;
    let mut skipped = 0usize;
    for &(tag, source) in migrations {
        let already_recorded = metadata::common::fetch_migration_state(session, keyspace, metadata_keyspace, tag)
            .await?
            .is_some();
        if already_recorded {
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
/// Returns `Err` if the query fails or rows cannot be deserialised.
pub async fn status(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<StatusReport, MigrationError> {
    let mut prepared = session
        .prepare(format!(
            "SELECT name, status FROM {metadata_keyspace}.migrations WHERE ks = ?"
        ))
        .await?;
    prepared.set_consistency(Quorum);

    let result = session.execute(&prepared, (keyspace,)).await?;
    let rows_result = result.into_rows_result()?;

    let mut records: Vec<StatusRow> = rows_result
        .rows::<(String, Option<String>)>()?
        .filter_map(|r| r.ok())
        .map(|(name, s)| StatusRow {
            name,
            status: s.unwrap_or_else(|| "UNKNOWN".to_owned()),
        })
        .collect();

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
/// Returns `Err` if any database operation fails for an unexpected reason.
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
