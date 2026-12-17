use std::future::Future;

use uuid::Uuid;

use crate::scylla_session_wrapper::Session;
use crate::{metadata, metadata::migration_errors::MigrationError};

/// Largest TTL CQL accepts (20 years), in seconds.
const MAX_LOCK_TIMEOUT_SECS: i64 = 630_720_000;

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

/// Validates the lock TTL. Zero is rejected because a CQL TTL of 0 means "never expires",
/// which would leave the lock held forever if the holder crashed.
fn validate_lock_timeout(secs: i64) -> Result<(), MigrationError> {
    if (1..=MAX_LOCK_TIMEOUT_SECS).contains(&secs) {
        Ok(())
    } else {
        Err(MigrationError::InvalidLockTimeout(secs))
    }
}

/// Fails with `PotentiallyUnmanagedKeyspace` if `keyspace` has tables but no recorded
/// migrations in `metadata_keyspace`.
async fn ensure_keyspace_is_managed(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
) -> Result<(), MigrationError> {
    let recorded = metadata::common::get_executed_migrations(session, keyspace, metadata_keyspace).await?;
    if recorded.is_empty() && metadata::schema_utils::keyspace_has_tables(session, keyspace).await? {
        return Err(MigrationError::PotentiallyUnmanagedKeyspace {
            keyspace: keyspace.to_owned(),
            metadata_keyspace: metadata_keyspace.to_owned(),
        });
    }
    Ok(())
}

/// Runs `body` while holding the distributed schema lock for `keyspace`.
///
/// The lock is always released, whatever happens while it is held, and the first error
/// encountered is the one returned. Once `body` has run, the stored schema version is
/// updated even if `body` failed: migrations that completed before the failure are already
/// recorded, so the stored version has to match the schema they left behind.
async fn with_schema_lock<B, Fut>(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    schema_lock_timeout: i64,
    body: B,
) -> Result<(), MigrationError>
where
    B: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), MigrationError>>,
{
    let Some(lock) =
        metadata::common::lock_schema_updates(session, keyspace, metadata_keyspace, schema_lock_timeout).await?
    else {
        return Err(MigrationError::LockNotAcquired);
    };

    let result = run_locked(session, keyspace, metadata_keyspace, lock, body).await;

    match metadata::common::unlock_schema_updates(session, keyspace, metadata_keyspace, lock).await {
        Ok(true) => {}
        Ok(false) => log::warn!(
            "Migration lock for keyspace {keyspace} had already expired or been taken over when releasing it"
        ),
        Err(unlock_err) => {
            if result.is_ok() {
                return Err(unlock_err);
            }
            log::error!("Failed to release migration lock for keyspace {keyspace}: {unlock_err}");
        }
    }
    result
}

async fn run_locked<B, Fut>(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    lock: Uuid,
    body: B,
) -> Result<(), MigrationError>
where
    B: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), MigrationError>>,
{
    metadata::common::check_schema_consistency(session, keyspace, metadata_keyspace).await?;

    let body_result = body().await;
    let update_result = metadata::common::update_migration_metadata(session, keyspace, metadata_keyspace, lock).await;

    match (body_result, update_result) {
        (Err(body_err), Err(update_err)) => {
            log::error!("Failed to record schema version for keyspace {keyspace} after a failed run: {update_err}");
            Err(body_err)
        }
        (body_result, update_result) => body_result.and(update_result),
    }
}

/// Runs all pending migrations inside a distributed schema lock.
///
/// Ensures the metadata tables exist, then runs `migrate_all_fn` under the lock. The lock
/// is always released before returning, and the stored schema version always reflects the
/// migrations that were recorded, even when the run fails partway through.
///
/// `up` and `down` functions run with `session` switched to `keyspace` (`USE keyspace`), so
/// they can use unqualified table names. This changes the current keyspace of `session`.
///
/// `schema_lock_timeout` is the lock TTL in seconds (1 to 630720000). If the process dies
/// while holding the lock, other instances can acquire it once the TTL has passed.
///
/// Pass [`METADATA_KEYSPACE`][crate::METADATA_KEYSPACE] as `metadata_keyspace` to use the
/// default (`scylla_rs_migrate`). Pass a custom string to isolate metadata for this project.
/// The name must contain only ASCII letters, digits, and underscores.
///
/// # Errors
///
/// Returns `Err(LockNotAcquired)` if another instance holds the lock, or `Err` if
/// validation, setup, the schema consistency check, `migrate_all_fn`, or recording the
/// schema version fails.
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
    validate_lock_timeout(schema_lock_timeout)?;
    metadata::setup::execute(session, keyspace, metadata_keyspace).await?;
    ensure_keyspace_is_managed(session, keyspace, metadata_keyspace).await?;

    with_schema_lock(
        session,
        keyspace,
        metadata_keyspace,
        schema_lock_timeout,
        || migrate_all_fn(session, keyspace, metadata_keyspace),
    )
    .await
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
/// Does not acquire the distributed lock; call this only from within a [`rollback`] context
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
/// Same as [`migrate`], but runs `migrate_up_fn(session, keyspace, metadata_keyspace, count)`.
/// Pass the `migrate_up` function generated by
/// [`define_migrations!`][crate::define_migrations].
///
/// # Errors
///
/// Same as [`migrate`].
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
    validate_lock_timeout(schema_lock_timeout)?;
    metadata::setup::execute(session, keyspace, metadata_keyspace).await?;
    ensure_keyspace_is_managed(session, keyspace, metadata_keyspace).await?;

    with_schema_lock(
        session,
        keyspace,
        metadata_keyspace,
        schema_lock_timeout,
        || migrate_up_fn(session, keyspace, metadata_keyspace, count),
    )
    .await
}

/// Rolls back the last `count` applied migrations inside a distributed schema lock.
///
/// Runs `migrate_down_fn(session, keyspace, metadata_keyspace, count)` under the same lock
/// and guarantees as [`migrate`]. Pass the `migrate_down` function generated by
/// [`define_migrations!`][crate::define_migrations]. Like [`migrate`], this switches
/// `session` to `keyspace` before any `down` function runs.
///
/// # Errors
///
/// Returns `Err(LockNotAcquired)` if another instance holds the lock, or `Err` if
/// validation, switching keyspace, the schema consistency check, `migrate_down_fn`, or
/// recording the schema version fails.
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
    validate_lock_timeout(schema_lock_timeout)?;
    session.use_keyspace(keyspace, false).await?;

    with_schema_lock(
        session,
        keyspace,
        metadata_keyspace,
        schema_lock_timeout,
        || migrate_down_fn(session, keyspace, metadata_keyspace, count),
    )
    .await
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
/// `status = 'FAILED'` are considered recorded (not pending); they require manual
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

/// Splits a CQL script into statements on `;`, ignoring semicolons inside string literals
/// (`'...'`), quoted identifiers (`"..."`), `$$`-quoted function bodies and comments
/// (`--`, `//`, `/* */`). Statements that contain nothing but comments are dropped.
fn split_statements(cql: &str) -> impl Iterator<Item = &str> {
    let bytes = cql.as_bytes();
    let len = bytes.len();
    // Index just past the first occurrence of `pat` at or after `from`, or `len`.
    let skip_past = |from: usize, pat: &str| cql[from..].find(pat).map_or(len, |p| from + p + pat.len());

    let mut statements = Vec::new();
    let mut start = 0;
    let mut has_code = false;
    let mut i = 0;
    while i < len {
        let next = bytes.get(i + 1).copied();
        match (bytes[i], next) {
            (quote @ (b'\'' | b'"'), _) => {
                has_code = true;
                i += 1;
                // A doubled quote is an escaped quote inside the literal.
                while i < len {
                    if bytes[i] == quote {
                        if bytes.get(i + 1) == Some(&quote) {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            (b'$', Some(b'$')) => {
                has_code = true;
                i = skip_past(i + 2, "$$");
            }
            (b'-', Some(b'-')) | (b'/', Some(b'/')) => i = skip_past(i + 2, "\n"),
            (b'/', Some(b'*')) => i = skip_past(i + 2, "*/"),
            (b';', _) => {
                if has_code {
                    statements.push(cql[start..i].trim());
                }
                start = i + 1;
                has_code = false;
                i += 1;
            }
            (c, _) => {
                has_code |= !c.is_ascii_whitespace();
                i += 1;
            }
        }
    }
    if has_code {
        statements.push(cql[start..].trim());
    }
    statements.into_iter()
}

/// Splits `cql` into statements and executes them in order, unprepared.
///
/// Statements are separated by `;`. Semicolons inside string literals, quoted identifiers,
/// `$$`-quoted function bodies and comments do not split a statement.
///
/// # Errors
///
/// Returns `Err` at the first statement that fails; later statements are not run.
pub async fn execute_statements(session: &Session, cql: &str) -> Result<(), MigrationError> {
    for stmt in split_statements(cql) {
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
    fn semicolon_inside_string_literal_does_not_split() {
        let stmts: Vec<_> =
            split_statements("INSERT INTO t (a) VALUES ('x;y'); INSERT INTO t (a) VALUES ('it''s;')").collect();
        assert_eq!(stmts, ["INSERT INTO t (a) VALUES ('x;y')", "INSERT INTO t (a) VALUES ('it''s;')"]);
    }

    #[test]
    fn semicolon_inside_function_bodies_does_not_split() {
        let udf_quoted = "CREATE FUNCTION f(x int) RETURNS NULL ON NULL INPUT RETURNS int LANGUAGE lua AS 'return x; '";
        let udf_dollar = "CREATE FUNCTION g(x int) RETURNS NULL ON NULL INPUT RETURNS int LANGUAGE java AS $$ return x; $$";
        let script = format!("{udf_quoted};\n{udf_dollar};");
        let stmts: Vec<_> = split_statements(&script).collect();
        assert_eq!(stmts, [udf_quoted, udf_dollar]);
    }

    #[test]
    fn semicolon_inside_quoted_identifier_does_not_split() {
        let stmts: Vec<_> = split_statements(r#"CREATE TABLE "we;ird" (id int PRIMARY KEY)"#).collect();
        assert_eq!(stmts.len(), 1);
    }

    #[test]
    fn comments_do_not_split_and_comment_only_statements_are_dropped() {
        let script = "-- setup; part one\nCREATE TABLE a (id int PRIMARY KEY); // trailing; note\n\
                      /* block; comment */ CREATE TABLE b (id int PRIMARY KEY);\n-- end;";
        let stmts: Vec<_> = split_statements(script).collect();
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].ends_with("CREATE TABLE a (id int PRIMARY KEY)"));
        assert!(stmts[1].ends_with("CREATE TABLE b (id int PRIMARY KEY)"));
    }

    #[test]
    fn lock_timeout_bounds() {
        assert!(validate_lock_timeout(1).is_ok());
        assert!(validate_lock_timeout(MAX_LOCK_TIMEOUT_SECS).is_ok());
        for bad in [0, -1, MAX_LOCK_TIMEOUT_SECS + 1] {
            assert!(matches!(
                validate_lock_timeout(bad),
                Err(MigrationError::InvalidLockTimeout(v)) if v == bad
            ));
        }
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
