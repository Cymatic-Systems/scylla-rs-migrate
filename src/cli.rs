use crate::{metadata, scylla_session_wrapper::Session, MigrationError};
use clap::Args;
use scylla::SessionBuilder;
use std::future::Future;

/// Connection parameters parsed from CLI args or environment variables.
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
}

pub async fn connect(config: &Config) -> Result<Session, MigrationError> {
    let builder = SessionBuilder::new().known_nodes([&config.uri]);
    let session = match (&config.user, &config.password) {
        (Some(u), Some(p)) => builder.user(u, p).build().await?,
        _ => builder.build().await?,
    };
    Ok(Session::new(session))
}

/// Connect and run all pending migrations. Intended for use in a project's migration binary.
///
/// # Example
///
/// ```rust,no_run
/// // src/bin/migrate.rs
/// use scylla_rs_migrate::cli::{Config, run};
///
/// #[tokio::main]
/// async fn main() {
///     let config = Config {
///         uri: "localhost:9042".into(),
///         keyspace: "my_app".into(),
///         user: None,
///         password: None,
///         lock_timeout_secs: 300,
///     };
///     run(config, app::migrations::migrate_all).await.unwrap();
/// }
/// ```
pub async fn run<F, Fut>(config: Config, migrate_all: F) -> Result<(), MigrationError>
where
    F: FnOnce(&Session) -> Fut,
    Fut: Future<Output = Result<(), MigrationError>>,
{
    let session = connect(&config).await?;

    metadata::setup::execute(&session, &config.keyspace).await?;

    let lock = match metadata::common::lock_schema_updates(&session, config.lock_timeout_secs).await? {
        None => {
            log::warn!("Unable to acquire schema lock; another instance may be migrating");
            return Ok(());
        }
        Some(uuid) => uuid,
    };

    metadata::common::check_schema_consistency(&session, &config.keyspace).await?;

    if let Err(e) = migrate_all(&session).await {
        metadata::common::unlock_schema_updates(&session, lock).await?;
        return Err(e);
    }

    metadata::common::update_migration_metadata(&session, &config.keyspace).await?;
    metadata::common::unlock_schema_updates(&session, lock).await?;
    Ok(())
}
