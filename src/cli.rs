use crate::{migration, scylla_session_wrapper::Session, MigrationError, METADATA_KEYSPACE};
use clap::Args;
use scylla::client::session_builder::SessionBuilder;
use std::future::Future;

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

pub async fn connect(config: &Config) -> Result<Session, MigrationError> {
    let builder = SessionBuilder::new().known_nodes([&config.uri]);
    let session = match (&config.user, &config.password) {
        (Some(u), Some(p)) => builder.user(u, p).build().await?,
        _ => builder.build().await?,
    };
    Ok(Session::new(session))
}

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
