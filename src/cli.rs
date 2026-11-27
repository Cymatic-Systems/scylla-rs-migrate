use crate::{migration, scylla_session_wrapper::Session, MigrationError};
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
    F: FnOnce(&Session, &str) -> Fut,
    Fut: Future<Output = Result<(), MigrationError>>,
{
    let session = connect(&config).await?;
    migration::migrate(&session, &config.keyspace, config.lock_timeout_secs, migrate_all).await
}
