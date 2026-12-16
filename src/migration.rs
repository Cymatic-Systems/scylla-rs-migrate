use std::future::Future;

use crate::scylla_session_wrapper::Session;
use crate::{metadata, metadata::migration_errors::MigrationError};

/// Validates that `ks` is a safe CQL keyspace name.
///
/// Only ASCII letters, digits, and underscores are allowed. This prevents CQL injection
/// when the name is interpolated into format strings for keyspace-qualified table references.
fn validate_metadata_keyspace(ks: &str) -> Result<(), MigrationError> {
    if ks.is_empty() || !ks.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(MigrationError::InvalidMetadataKeyspace(ks.to_owned()));
    }
    Ok(())
}

/// Runs all pending migrations inside a distributed schema lock.
///
/// Calls `setup::execute` to ensure the metadata keyspace and tables exist, acquires
/// the CAS lock, invokes `migrate_all_fn`, updates the stored schema version, and
/// releases the lock. If the lock cannot be acquired, returns `Err(LockNotAcquired)`.
///
/// Pass [`METADATA_KEYSPACE`][crate::METADATA_KEYSPACE] as `metadata_keyspace` to use the
/// default (`scylla_rs_migrate`). Pass a custom string to isolate metadata for this project.
/// The name must contain only ASCII letters, digits, and underscores.
///
/// # Errors
///
/// Returns `Err` if setup, locking, schema consistency check, `migrate_all_fn`, or the
/// metadata update fails.
pub async fn migrate<'s, F, Fut>(
    session: &'s Session,
    keyspace: &'s str,
    schema_lock_timeout: i64,
    metadata_keyspace: &'s str,
    migrate_all_fn: F,
) -> Result<(), MigrationError>
where
    F: FnOnce(&'s Session, &'s str, &'s str) -> Fut,
    Fut: Future<Output = Result<(), MigrationError>> + 's,
{
    validate_metadata_keyspace(metadata_keyspace)?;

    metadata::setup::execute(session, keyspace, metadata_keyspace).await?;

    let recorded = metadata::common::get_executed_migrations(session, keyspace, metadata_keyspace).await?;
    if recorded.is_empty() && metadata::schema_utils::keyspace_has_tables(session, keyspace).await? {
        return Err(MigrationError::PotentiallyUnmanagedKeyspace {
            keyspace: keyspace.to_owned(),
            metadata_keyspace: metadata_keyspace.to_owned(),
        });
    }

    let Some(lock) =
        metadata::common::lock_schema_updates(session, keyspace, metadata_keyspace, schema_lock_timeout).await?
    else {
        return Err(MigrationError::LockNotAcquired);
    };

    metadata::common::check_schema_consistency(session, keyspace, metadata_keyspace).await?;

    if let Err(e) = migrate_all_fn(session, keyspace, metadata_keyspace).await {
        metadata::common::unlock_schema_updates(session, keyspace, metadata_keyspace, lock).await?;
        return Err(e);
    };

    metadata::common::update_migration_metadata(session, keyspace, metadata_keyspace).await?;

    metadata::common::unlock_schema_updates(session, keyspace, metadata_keyspace, lock).await?;
    Ok(())
}

/// Runs a single migration's `up` function and records it on success.
///
/// `source` is the raw source text of the migration file (embed via `include_str!`). Its
/// SHA-256 checksum is stored on first apply and verified on every subsequent run.
/// A mismatch means the file was edited after the migration was applied and returns
/// `Err(ChecksumMismatch)`.
///
/// If `up` fails, calls `down` to roll back and returns the original error.
///
/// # Errors
///
/// Returns `Err` if `up` fails (after attempting rollback via `down`), if `down` itself
/// fails, if recording the successful migration fails, or if the stored checksum does not
/// match the current source.
pub async fn run_migration<
    'a,
    T1: Future<Output = Result<(), MigrationError>> + 'a,
    T2: Future<Output = Result<(), MigrationError>> + 'a,
>(
    session: &'a Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
    up: fn(&'a Session) -> T1,
    down: fn(&'a Session) -> T2,
    source: &str,
) -> Result<(), MigrationError> {
    let checksum = compute_checksum(source);
    let state = metadata::common::fetch_migration_state(session, keyspace, metadata_keyspace, tag).await?;

    match state {
        Some(metadata::common::MigrationRecord::Failed) => {
            return Err(MigrationError::PreviouslyFailedMigration(tag.to_owned()));
        }
        Some(metadata::common::MigrationRecord::Applied { checksum: stored }) => {
            if stored != checksum {
                return Err(MigrationError::ChecksumMismatch(tag.to_owned()));
            }
            log::debug!("Migration {} already recorded, skipping", tag);
            return Ok(());
        }
        None => {}
    }

    let applied = metadata::common::get_executed_migrations(session, keyspace, metadata_keyspace).await?;
    if let Some(later) = applied.iter().find(|t| t.as_str() > tag) {
        return Err(MigrationError::OutOfOrder {
            tag: tag.to_owned(),
            applied_after: later.clone(),
        });
    }

    log::info!("Running migration {}", tag);
    match up(session).await {
        Err(err) => {
            log::error!("Rolling back migration {} due to an error: {}", tag, err);
            if let Err(down_err) = down(session).await {
                log::error!(
                    "Rollback of migration {} also failed: {}. Recording as FAILED.",
                    tag, down_err
                );
                metadata::common::record_failed_migration(session, keyspace, metadata_keyspace, tag, &checksum).await?;
                return Err(down_err);
            }
            Err(err)
        }
        Ok(..) => {
            metadata::common::add_successful_migration(session, keyspace, metadata_keyspace, tag, &checksum).await?;
            Ok(())
        }
    }
}

/// Computes the checksum for a migration source string.
///
/// This is the same function used internally by [`run_migration`] to produce the hash
/// stored in the metadata table on first apply and compared on every subsequent run.
/// Expose it here so callers can inspect or verify checksums without running a migration.
///
/// The hash is SHA-256 of the source after normalisation through the Rust token stream,
/// which strips comments and collapses whitespace. Only real code changes (different CQL
/// literals, altered logic, renamed identifiers) produce a different hash.
/// Falls back to hashing the raw bytes if the source cannot be tokenised.
///
/// # Example
///
/// ```rust,ignore
/// let source = std::fs::read_to_string("src/migrations/v202411201530_create_users.rs")?;
/// let checksum = scylla_rs_migrate::compute_checksum(&source);
/// println!("{checksum}"); // 64-character lowercase hex string
/// ```
pub fn compute_checksum(source: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let normalised = source
        .parse::<proc_macro2::TokenStream>()
        .map_or_else(|_| source.to_owned(), |ts| ts.to_string());

    let hash = Sha256::digest(normalised.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in &hash {
        write!(out, "{byte:02x}").expect("writing to String is infallible");
    }
    out
}

/// Runs the `down` function for `tag` and removes its record from the metadata table.
///
/// Does not acquire the distributed lock — call this only from within a [`rollback`] context
/// or from the generated `migrate_down` function (which is called by [`rollback`]).
///
/// # Errors
///
/// Returns `Err` if `down` fails or if the metadata DELETE query fails.
pub async fn rollback_migration<'a, T>(
    session: &'a Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
    down: fn(&'a Session) -> T,
) -> Result<(), MigrationError>
where
    T: Future<Output = Result<(), MigrationError>> + 'a,
{
    log::info!("Rolling back migration {}", tag);
    down(session).await.map_err(|e| {
        log::error!("Rollback of migration {} failed: {}", tag, e);
        e
    })?;
    metadata::common::delete_migration_record(session, keyspace, metadata_keyspace, tag).await
}

/// Runs at most `count` pending migrations inside a distributed schema lock.
///
/// Behaves identically to [`migrate`] but delegates to `migrate_up_fn(session, keyspace,
/// metadata_keyspace, count)` instead of a function with no count parameter. The generated
/// `migrate_up` function (from [`define_migrations!`][crate::define_migrations]) implements
/// this signature and limits execution to the first `count` pending migrations.
///
/// Pass [`METADATA_KEYSPACE`][crate::METADATA_KEYSPACE] as `metadata_keyspace` to use the
/// default (`scylla_rs_migrate`).
///
/// # Errors
///
/// Returns `Err` if setup, locking, schema consistency check, `migrate_up_fn`, or the
/// metadata update fails.
pub async fn migrate_partial<'s, F, Fut>(
    session: &'s Session,
    keyspace: &'s str,
    schema_lock_timeout: i64,
    metadata_keyspace: &'s str,
    count: usize,
    migrate_up_fn: F,
) -> Result<(), MigrationError>
where
    F: FnOnce(&'s Session, &'s str, &'s str, usize) -> Fut,
    Fut: Future<Output = Result<(), MigrationError>> + 's,
{
    validate_metadata_keyspace(metadata_keyspace)?;

    metadata::setup::execute(session, keyspace, metadata_keyspace).await?;

    let recorded = metadata::common::get_executed_migrations(session, keyspace, metadata_keyspace).await?;
    if recorded.is_empty() && metadata::schema_utils::keyspace_has_tables(session, keyspace).await? {
        return Err(MigrationError::PotentiallyUnmanagedKeyspace {
            keyspace: keyspace.to_owned(),
            metadata_keyspace: metadata_keyspace.to_owned(),
        });
    }

    let Some(lock) =
        metadata::common::lock_schema_updates(session, keyspace, metadata_keyspace, schema_lock_timeout).await?
    else {
        return Err(MigrationError::LockNotAcquired);
    };

    metadata::common::check_schema_consistency(session, keyspace, metadata_keyspace).await?;

    if let Err(e) = migrate_up_fn(session, keyspace, metadata_keyspace, count).await {
        metadata::common::unlock_schema_updates(session, keyspace, metadata_keyspace, lock).await?;
        return Err(e);
    };

    metadata::common::update_migration_metadata(session, keyspace, metadata_keyspace).await?;
    metadata::common::unlock_schema_updates(session, keyspace, metadata_keyspace, lock).await?;
    Ok(())
}

/// Rolls back the last `count` applied migrations inside a distributed schema lock.
///
/// Acquires the CAS lock, runs `migrate_down_fn(session, keyspace, metadata_keyspace, count)`,
/// updates the stored schema version, and releases the lock. The generated `migrate_down`
/// function (from [`define_migrations!`][crate::define_migrations]) implements this signature
/// and rolls back migrations in reverse order.
///
/// Pass [`METADATA_KEYSPACE`][crate::METADATA_KEYSPACE] as `metadata_keyspace` to use the
/// default (`scylla_rs_migrate`).
///
/// # Errors
///
/// Returns `Err` if locking, schema consistency check, `migrate_down_fn`, or the metadata
/// update fails.
pub async fn rollback<'s, F, Fut>(
    session: &'s Session,
    keyspace: &'s str,
    schema_lock_timeout: i64,
    metadata_keyspace: &'s str,
    count: usize,
    migrate_down_fn: F,
) -> Result<(), MigrationError>
where
    F: FnOnce(&'s Session, &'s str, &'s str, usize) -> Fut,
    Fut: Future<Output = Result<(), MigrationError>> + 's,
{
    validate_metadata_keyspace(metadata_keyspace)?;

    let Some(lock) =
        metadata::common::lock_schema_updates(session, keyspace, metadata_keyspace, schema_lock_timeout).await?
    else {
        return Err(MigrationError::LockNotAcquired);
    };

    metadata::common::check_schema_consistency(session, keyspace, metadata_keyspace).await?;

    if let Err(e) = migrate_down_fn(session, keyspace, metadata_keyspace, count).await {
        metadata::common::unlock_schema_updates(session, keyspace, metadata_keyspace, lock).await?;
        return Err(e);
    };

    metadata::common::update_migration_metadata(session, keyspace, metadata_keyspace).await?;
    metadata::common::unlock_schema_updates(session, keyspace, metadata_keyspace, lock).await?;
    Ok(())
}

/// Updates the stored checksum for `tag` to match the current `source`.
///
/// Use this after intentionally modifying an already-applied migration file. The new checksum
/// is computed from the normalized token stream of `source`, matching the behavior of
/// `run_migration`.
///
/// # Errors
///
/// Returns `Err(MigrationNotFound)` if the migration has not been applied, or any database
/// error encountered while reading or writing the metadata table.
pub async fn revalidate_migration(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
    source: &str,
) -> Result<(), MigrationError> {
    validate_metadata_keyspace(metadata_keyspace)?;
    let state = metadata::common::fetch_migration_state(session, keyspace, metadata_keyspace, tag).await?;
    if state.is_none() {
        return Err(MigrationError::MigrationNotFound(tag.to_owned()));
    }
    let checksum = compute_checksum(source);
    metadata::common::update_migration_checksum(session, keyspace, metadata_keyspace, tag, &checksum).await
}

/// Records a migration as applied without executing its `up` function.
///
/// Use this to adopt migrations that describe schema that already exists in the database.
/// If the migration is already recorded as `APPLIED`, the call is a no-op. If it is
/// recorded as `FAILED`, returns `Err(PreviouslyFailedMigration)`.
///
/// The checksum is computed from `source` using the same algorithm as [`run_migration`],
/// so a subsequent `migrate` call will verify it correctly.
///
/// # Errors
///
/// Returns `Err` if the migration is in a `FAILED` state, or if any database operation fails.
pub async fn baseline_migration(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    tag: &str,
    source: &str,
) -> Result<(), MigrationError> {
    let state = metadata::common::fetch_migration_state(session, keyspace, metadata_keyspace, tag).await?;
    match state {
        Some(metadata::common::MigrationRecord::Applied { .. }) => {
            log::debug!("Migration {} already applied, skipping baseline", tag);
            return Ok(());
        }
        Some(metadata::common::MigrationRecord::Failed) => {
            return Err(MigrationError::PreviouslyFailedMigration(tag.to_owned()));
        }
        None => {}
    }
    let checksum = compute_checksum(source);
    metadata::common::add_successful_migration(session, keyspace, metadata_keyspace, tag, &checksum).await
}

/// Returns the subset of `known_tags` that have not yet been recorded in the database.
///
/// Tags are returned in the same order they appear in `known_tags`. Tags recorded with
/// `status = 'FAILED'` are considered recorded (not pending) — they require manual
/// intervention and will not be run by [`run_migration`].
///
/// Intended for CI/CD pre-deploy checks: call the generated `pending_migrations` function
/// from your migration module, which passes the full compiled-in tag list automatically.
///
/// # Errors
///
/// Returns `Err` if fetching the recorded migration set fails.
pub async fn get_pending_migrations<'a>(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    known_tags: &[&'a str],
) -> Result<Vec<&'a str>, MigrationError> {
    let recorded = metadata::common::get_executed_migrations(session, keyspace, metadata_keyspace).await?;
    Ok(known_tags.iter().copied().filter(|t| !recorded.contains(*t)).collect())
}

/// Verifies that every migration recorded in the database is present in `known_tags`.
///
/// Called at the start of the generated `migrate_all` function with the full slice of
/// compiled-in migration tags. If any applied migration is absent from `known_tags`, returns
/// `Err(MissingMigration)` before any `up` function executes.
///
/// # Errors
///
/// Returns `Err(MissingMigration(tag))` for the first applied migration whose tag is not
/// found in `known_tags`, or any database error encountered while fetching applied migrations.
pub async fn check_missing_migrations(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    known_tags: &[&str],
) -> Result<(), MigrationError> {
    let applied = metadata::common::get_executed_migrations(session, keyspace, metadata_keyspace).await?;
    for tag in &applied {
        if !known_tags.contains(&tag.as_str()) {
            return Err(MigrationError::MissingMigration(tag.clone()));
        }
    }
    Ok(())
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
        #[cfg(debug_assertions)]
        log::trace!("Executing CQL statement: {}", stmt);
        if let Err(e) = session.query_unpaged(stmt, ()).await {
            log::error!("An error occurred while executing CQL statement: {}", e);
            return Err(MigrationError::QueryError(e));
        }
        log::trace!("Executed CQL statement successfully");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_two_statements() {
        let stmts: Vec<_> = split_statements(
            "CREATE TABLE t1 (id uuid PRIMARY KEY); CREATE TABLE t2 (id uuid PRIMARY KEY)",
        )
        .collect();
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

    #[test]
    fn valid_metadata_keyspace_passes() {
        assert!(validate_metadata_keyspace("scylla_rs_migrate").is_ok());
        assert!(validate_metadata_keyspace("my_project_meta").is_ok());
        assert!(validate_metadata_keyspace("Meta123").is_ok());
    }

    #[test]
    fn empty_metadata_keyspace_fails() {
        assert!(matches!(
            validate_metadata_keyspace(""),
            Err(MigrationError::InvalidMetadataKeyspace(_))
        ));
    }

    #[test]
    fn metadata_keyspace_with_hyphen_fails() {
        assert!(matches!(
            validate_metadata_keyspace("my-project"),
            Err(MigrationError::InvalidMetadataKeyspace(_))
        ));
    }

    #[test]
    fn metadata_keyspace_with_dot_fails() {
        assert!(matches!(
            validate_metadata_keyspace("my.keyspace"),
            Err(MigrationError::InvalidMetadataKeyspace(_))
        ));
    }

    #[test]
    fn metadata_keyspace_with_semicolon_fails() {
        assert!(matches!(
            validate_metadata_keyspace("ks; DROP TABLE"),
            Err(MigrationError::InvalidMetadataKeyspace(_))
        ));
    }
}
