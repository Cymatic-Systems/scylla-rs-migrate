use std::future::Future;

use crate::scylla_session_wrapper::Session;
use crate::{metadata, metadata::migration_errors::MigrationError};

/// Runs the full migration flow: setup → lock → consistency check → migrations → update metadata → unlock.
///
/// `migrate_all_fn` is the user-supplied function that iterates over their pending migrations
/// (typically generated via [`eachmodule::template!`] in their own `migrations/mod.rs`).
pub async fn migrate<F, Fut>(
    session: &Session,
    keyspace: &str,
    schema_lock_timeout: i64,
    migrate_all_fn: F,
) -> Result<(), MigrationError>
where
    F: FnOnce(&Session) -> Fut,
    Fut: Future<Output = Result<(), MigrationError>>,
{
    // setup keyspace and migration table
    metadata::setup::execute(session, keyspace).await?;

    let lock = match metadata::common::lock_schema_updates(session, schema_lock_timeout).await? {
        // todo: Maybe call session.await_schema_agreement() and return?
        None => {
            log::warn!("Warn: Unable to lock migrations table");
            return Ok(());
        }
        Some(lock_uuid) => lock_uuid,
    };

    metadata::common::check_schema_consistency(session, keyspace).await?;

    if let Err(e) = migrate_all_fn(session).await {
        metadata::common::unlock_schema_updates(session, lock).await?;
        return Err(e);
    };

    metadata::common::update_migration_metadata(session, keyspace).await?;

    metadata::common::unlock_schema_updates(session, lock).await?;
    Ok(())
}

/// Runs a single migration step: calls `up`, records it on success, calls `down` on failure.
///
/// Used inside the user's `migrate_all` function alongside [`eachmodule::template!`].
pub async fn run_migration<
    'a,
    T1: Future<Output = Result<(), MigrationError>> + 'a,
    T2: Future<Output = Result<(), MigrationError>> + 'a,
>(
    session: &'a Session,
    tag: &str,
    up: fn(&'a Session) -> T1,
    down: fn(&'a Session) -> T2,
) -> Result<(), MigrationError> {
    log::info!("Running migration {}", tag);
    match up(session).await {
        Err(err) => {
            log::error!(
                "Rolling back migration {} due to an error: {}",
                tag,
                err.to_string()
            );
            down(session).await?;
            Err(err)
        }
        Ok(..) => {
            metadata::common::add_successful_migration(session, tag).await?;
            Ok(())
        }
    }
}

/// Executes a string of semicolon-separated CQL statements one by one.
///
/// Useful inside `up` and `down` migration functions.
pub async fn execute_statements(session: &Session, cql: &str) -> Result<(), MigrationError> {
    for stmt in cql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        log::trace!("Preparing CQL statement: {}", stmt);
        let prepared = session.prepare(format!("{};", stmt)).await?;
        log::trace!("Executing prepared CQL statement");
        let result = session.execute(&prepared, ()).await;
        if let Err(e) = result {
            log::error!(
                "An error occurred while executing CQL statement: {}",
                e.to_string()
            );
            return Err(MigrationError::QueryError(e));
        }
        log::trace!("Executed prepared CQL statement successfully");
    }
    Ok(())
}
