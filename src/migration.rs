use std::future::Future;

use crate::scylla_session_wrapper::Session;
use crate::{metadata, metadata::migration_errors::MigrationError};

/// Runs all pending migrations inside a distributed schema lock.
///
/// Calls `setup::execute` to ensure the metadata keyspace and tables exist, acquires
/// the CAS lock, invokes `migrate_all_fn`, updates the stored schema version, and
/// releases the lock. If the lock cannot be acquired, returns `Ok(())` without running
/// migrations (another node holds the lock).
///
/// # Errors
///
/// Returns `Err` if setup, locking, schema consistency check, `migrate_all_fn`, or the
/// metadata update fails.
pub async fn migrate<'s, F, Fut>(
    session: &'s Session,
    keyspace: &'s str,
    schema_lock_timeout: i64,
    migrate_all_fn: F,
) -> Result<(), MigrationError>
where
    F: FnOnce(&'s Session, &'s str) -> Fut,
    Fut: Future<Output = Result<(), MigrationError>> + 's,
{
    metadata::setup::execute(session, keyspace).await?;

    let Some(lock) = metadata::common::lock_schema_updates(session, keyspace, schema_lock_timeout).await? else {
        log::warn!("Warn: Unable to lock migrations table");
        return Ok(());
    };

    metadata::common::check_schema_consistency(session, keyspace).await?;

    if let Err(e) = migrate_all_fn(session, keyspace).await {
        metadata::common::unlock_schema_updates(session, keyspace, lock).await?;
        return Err(e);
    };

    metadata::common::update_migration_metadata(session, keyspace).await?;

    metadata::common::unlock_schema_updates(session, keyspace, lock).await?;
    Ok(())
}

/// Runs a single migration's `up` function and records it on success.
///
/// If `up` fails, calls `down` to roll back and returns the original error.
///
/// # Errors
///
/// Returns `Err` if `up` fails (after attempting rollback via `down`), if `down` itself
/// fails, or if recording the successful migration fails.
pub async fn run_migration<
    'a,
    T1: Future<Output = Result<(), MigrationError>> + 'a,
    T2: Future<Output = Result<(), MigrationError>> + 'a,
>(
    session: &'a Session,
    keyspace: &str,
    tag: &str,
    up: fn(&'a Session) -> T1,
    down: fn(&'a Session) -> T2,
) -> Result<(), MigrationError> {
    let done = metadata::common::get_executed_migrations(session, keyspace).await?;
    if done.contains(tag) {
        log::debug!("Migration {} already recorded, skipping", tag);
        return Ok(());
    }
    log::info!("Running migration {}", tag);
    match up(session).await {
        Err(err) => {
            log::error!(
                "Rolling back migration {} due to an error: {}",
                tag,
                err
            );
            down(session).await?;
            Err(err)
        }
        Ok(..) => {
            metadata::common::add_successful_migration(session, keyspace, tag).await?;
            Ok(())
        }
    }
}

fn split_statements(cql: &str) -> impl Iterator<Item = &str> {
    cql.split(';').map(str::trim).filter(|s| !s.is_empty())
}

/// Splits `cql` on `;` and executes each statement as a prepared query.
///
/// # Errors
///
/// Returns `Err` if any statement fails to prepare or execute.
pub async fn execute_statements(session: &Session, cql: &str) -> Result<(), MigrationError> {
    for stmt in split_statements(cql) {
        log::trace!("Preparing CQL statement: {}", stmt);
        let prepared = session.prepare(format!("{};", stmt)).await?;
        log::trace!("Executing prepared CQL statement");
        let result = session.execute(&prepared, ()).await;
        if let Err(e) = result {
            log::error!(
                "An error occurred while executing CQL statement: {}",
                e
            );
            return Err(MigrationError::QueryError(e));
        }
        log::trace!("Executed prepared CQL statement successfully");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_two_statements() {
        let stmts: Vec<_> = split_statements("CREATE TABLE t1 (id uuid PRIMARY KEY); CREATE TABLE t2 (id uuid PRIMARY KEY)").collect();
        assert_eq!(stmts.len(), 2);
        assert_eq!(stmts[0], "CREATE TABLE t1 (id uuid PRIMARY KEY)");
        assert_eq!(stmts[1], "CREATE TABLE t2 (id uuid PRIMARY KEY)");
    }

    #[test]
    fn trailing_semicolon_is_not_an_extra_statement() {
        let stmts: Vec<_> = split_statements("CREATE TABLE t1 (id uuid PRIMARY KEY);").collect();
        assert_eq!(stmts.len(), 1);
    }

    #[test]
    fn empty_input_produces_no_statements() {
        let stmts: Vec<_> = split_statements("").collect();
        assert_eq!(stmts.len(), 0);
    }

    #[test]
    fn whitespace_only_input_produces_no_statements() {
        let stmts: Vec<_> = split_statements("  \n  ").collect();
        assert_eq!(stmts.len(), 0);
    }
}
