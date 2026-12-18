use std::future::Future;

use proc_macro2::{Delimiter, Group, Spacing, TokenStream, TokenTree};
use uuid::Uuid;

use crate::metadata::validate_keyspaces;
use crate::scylla_session_wrapper::Session;
use crate::{metadata, metadata::migration_errors::MigrationError};

/// Largest TTL CQL accepts (20 years), in seconds.
const MAX_LOCK_TIMEOUT_SECS: i64 = 630_720_000;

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

/// Runs `body` while holding the distributed lock for `keyspace`.
///
/// The lock is always released, whatever happens while it is held, and the first error
/// encountered is the one returned.
async fn with_lock<T, B, Fut>(
    session: &Session,
    keyspace: &str,
    metadata_keyspace: &str,
    schema_lock_timeout: i64,
    body: B,
) -> Result<T, MigrationError>
where
    B: FnOnce(Uuid) -> Fut,
    Fut: Future<Output = Result<T, MigrationError>>,
{
    let Some(lock) =
        metadata::common::lock_schema_updates(session, keyspace, metadata_keyspace, schema_lock_timeout).await?
    else {
        let holder = metadata::common::describe_lock_holder(session, keyspace, metadata_keyspace)
            .await
            .unwrap_or_else(|e| {
                log::warn!("Could not look up the migration lock holder for keyspace {keyspace}: {e}");
                None
            });
        return Err(MigrationError::LockNotAcquired { keyspace: keyspace.to_owned(), holder });
    };

    let result = body(lock).await;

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

/// Runs `body` under the lock after checking that the schema matches the stored version.
///
/// Once `body` has run, the stored schema version is updated even if `body` failed:
/// migrations that completed before the failure are already recorded, so the stored version
/// has to match the schema they left behind.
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
    with_lock(session, keyspace, metadata_keyspace, schema_lock_timeout, |lock| async move {
        metadata::common::check_schema_consistency(session, keyspace, metadata_keyspace).await?;

        let body_result = body().await;
        let update_result =
            metadata::common::update_migration_metadata(session, keyspace, metadata_keyspace, lock).await;

        match (body_result, update_result) {
            (Err(body_err), Err(update_err)) => {
                log::error!("Failed to record schema version for keyspace {keyspace} after a failed run: {update_err}");
                Err(body_err)
            }
            (body_result, update_result) => body_result.and(update_result),
        }
    })
    .await
}

/// Runs all pending migrations inside a distributed schema lock.
///
/// Ensures the metadata tables exist, then runs `migrate_all_fn` under the lock. The lock
/// is always released before returning, and the stored schema version always reflects the
/// migrations that were recorded, even when the run fails partway through.
///
/// `keyspace` must already exist; see [`metadata::setup::execute`] for how the metadata
/// keyspace is created. `up` and `down` functions run with `session` switched to `keyspace`
/// (`USE keyspace`), so they can use unqualified table names. This changes the current
/// keyspace of `session`.
///
/// `schema_lock_timeout` is the lock TTL in seconds (1 to 630720000). If the process dies
/// while holding the lock, other instances can acquire it once the TTL has passed.
///
/// Pass [`METADATA_KEYSPACE`][crate::METADATA_KEYSPACE] as `metadata_keyspace` to use the
/// default (`scylla_rs_migrate`), or a custom name to isolate metadata for this project.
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
/// checksum is stored on first apply and verified on every subsequent run. A mismatch means
/// the file was edited after the migration was applied and returns `Err(ChecksumMismatch)`.
///
/// If `up` fails, calls `down` to roll back and returns the error from `up`. If `down` fails
/// too, the migration is recorded as `FAILED` and `Err(RollbackFailed)` carries both errors.
///
/// # Errors
///
/// Returns `Err` if `up` fails, if recording the migration fails, if the stored checksum
/// does not match the current source, or if the migration is out of order or previously
/// failed.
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
    validate_keyspaces(keyspace, metadata_keyspace)?;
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
        Err(up_error) => {
            log::error!("Rolling back migration {} due to an error: {}", tag, up_error);
            if let Err(down_error) = down(session).await {
                log::error!("Rollback of migration {} also failed: {}. Recording as FAILED.", tag, down_error);
                metadata::common::record_failed_migration(session, keyspace, metadata_keyspace, tag, &checksum).await?;
                return Err(MigrationError::RollbackFailed {
                    tag: tag.to_owned(),
                    up_error: Box::new(up_error),
                    down_error: Box::new(down_error),
                });
            }
            Err(up_error)
        }
        Ok(()) => {
            metadata::common::add_successful_migration(session, keyspace, metadata_keyspace, tag, &checksum).await?;
            Ok(())
        }
    }
}

/// Computes the checksum for a migration source string.
///
/// This is the same function [`run_migration`] uses for the hash it stores on first apply and
/// compares on every subsequent run, so callers can inspect or verify checksums without
/// running a migration.
///
/// The hash is SHA-256 of the source after normalisation through the Rust token stream,
/// which ignores whitespace, formatting and comments, including doc comments. Only code
/// changes (different CQL literals, altered logic, renamed identifiers) produce a different
/// hash. Falls back to hashing the raw bytes if the source cannot be tokenised.
///
/// # Example
///
/// ```rust,ignore
/// let source = std::fs::read_to_string("src/migrations/v20241120153000_create_users.rs")?;
/// let checksum = scylla_rs_migrate::compute_checksum(&source);
/// println!("{checksum}"); // 64-character lowercase hex string
/// ```
pub fn compute_checksum(source: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let normalised = source.parse::<TokenStream>().map_or_else(
        |_| source.to_owned(),
        |ts| {
            let mut canonical = String::with_capacity(source.len());
            write_canonical(strip_doc_attributes(ts), &mut canonical);
            canonical
        },
    );

    let hash = Sha256::digest(normalised.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in &hash {
        // Writing to a String cannot fail.
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Removes `#[doc = ...]` and `#![doc = ...]` attributes, which is what doc comments
/// (`///`, `//!`, `/** */`, `/*! */`) become in a token stream.
fn strip_doc_attributes(tokens: TokenStream) -> TokenStream {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if let TokenTree::Punct(hash) = &tokens[i] {
            if hash.as_char() == '#' {
                let inner = matches!(tokens.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!');
                let group_index = if inner { i + 2 } else { i + 1 };
                if let Some(TokenTree::Group(group)) = tokens.get(group_index) {
                    if is_doc_attribute(group) {
                        i = group_index + 1;
                        continue;
                    }
                }
            }
        }
        out.push(match &tokens[i] {
            TokenTree::Group(group) => {
                TokenTree::Group(Group::new(group.delimiter(), strip_doc_attributes(group.stream())))
            }
            other => other.clone(),
        });
        i += 1;
    }
    out.into_iter().collect()
}

/// Two-character prefixes of Rust's multi-character operators (`::`, `->`, `<<=`, `..=`, ...).
const OPERATOR_PAIRS: [&str; 21] = [
    "::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=", "%=", "^=", "&=", "|=", "<<", ">>",
    "..", ".=",
];

/// Writes `tokens` in a canonical form that depends only on the token sequence: tokens are
/// separated by single spaces, except the characters of a multi-character operator and a
/// lifetime's quote, which are written together.
///
/// The form is defined here rather than taken from `TokenStream`'s `Display`, so stored
/// checksums do not depend on how a `proc-macro2` version formats tokens, and source
/// spacing such as `a:&b` versus `a: &b` does not matter.
fn write_canonical(tokens: TokenStream, out: &mut String) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (i, token) in tokens.iter().enumerate() {
        match token {
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::None => ("", ""),
                };
                out.push_str(open);
                out.push(' ');
                write_canonical(group.stream(), out);
                out.push_str(close);
            }
            TokenTree::Ident(ident) => out.push_str(&ident.to_string()),
            TokenTree::Literal(literal) => out.push_str(&literal.to_string()),
            TokenTree::Punct(punct) => {
                out.push(punct.as_char());
                let glued = punct.spacing() == Spacing::Joint
                    && match tokens.get(i + 1) {
                        Some(TokenTree::Punct(next)) => {
                            OPERATOR_PAIRS.contains(&[punct.as_char(), next.as_char()].iter().collect::<String>().as_str())
                        }
                        Some(TokenTree::Ident(_)) => punct.as_char() == '\'',
                        _ => false,
                    };
                if glued {
                    continue;
                }
            }
        }
        out.push(' ');
    }
}

fn is_doc_attribute(group: &Group) -> bool {
    group.delimiter() == Delimiter::Bracket
        && matches!(group.stream().into_iter().next(), Some(TokenTree::Ident(ident)) if ident == "doc")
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
    validate_keyspaces(keyspace, metadata_keyspace)?;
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
    validate_keyspaces(keyspace, metadata_keyspace)?;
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

/// Accepts the current schema of `keyspace` as the expected one, under the migration lock.
///
/// Use this after deciding that a schema change made outside the migration system (the
/// cause of [`MigrationError::SchemaMismatch`]) should be kept. Returns the differences that
/// were accepted, which is empty if the schema already matched.
///
/// # Errors
///
/// Returns `Err(LockNotAcquired)` if another instance holds the lock, or `Err` if
/// validation, setup, or any metadata query fails.
pub async fn accept_current_schema(
    session: &Session,
    keyspace: &str,
    schema_lock_timeout: i64,
    metadata_keyspace: &str,
) -> Result<Vec<String>, MigrationError> {
    validate_lock_timeout(schema_lock_timeout)?;
    metadata::setup::execute(session, keyspace, metadata_keyspace).await?;

    with_lock(session, keyspace, metadata_keyspace, schema_lock_timeout, |lock| async move {
        let Some(differences) = metadata::common::schema_drift(session, keyspace, metadata_keyspace).await? else {
            return Ok(Vec::new());
        };
        metadata::common::update_migration_metadata(session, keyspace, metadata_keyspace, lock).await?;
        log::info!("Accepted current schema of keyspace {keyspace}: {}", differences.join("; "));
        Ok(differences)
    })
    .await
}

/// Updates the stored checksum for `tag` to match the current `source`.
///
/// Use this after intentionally modifying an already-applied migration file. The new checksum
/// is computed with [`compute_checksum`], matching the behavior of `run_migration`.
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
    validate_keyspaces(keyspace, metadata_keyspace)?;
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
    validate_keyspaces(keyspace, metadata_keyspace)?;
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
    validate_keyspaces(keyspace, metadata_keyspace)?;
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
    validate_keyspaces(keyspace, metadata_keyspace)?;
    let applied = metadata::common::get_executed_migrations(session, keyspace, metadata_keyspace).await?;
    for tag in &applied {
        if !known_tags.contains(&tag.as_str()) {
            return Err(MigrationError::MissingMigration(tag.clone()));
        }
    }
    Ok(())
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
    for stmt in crate::cql::split_statements(cql) {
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
    use rstest::rstest;

    #[rstest]
    #[case(1)]
    #[case(300)]
    #[case(MAX_LOCK_TIMEOUT_SECS)]
    fn accepts_lock_timeouts_in_range(#[case] secs: i64) {
        // Given
        let timeout = secs;

        // When
        let result = validate_lock_timeout(timeout);

        // Then
        assert!(result.is_ok());
    }

    #[rstest]
    #[case(0)]
    #[case(-1)]
    #[case(i64::MIN)]
    #[case(MAX_LOCK_TIMEOUT_SECS + 1)]
    fn rejects_lock_timeouts_out_of_range(#[case] secs: i64) {
        // Given
        let timeout = secs;

        // When
        let result = validate_lock_timeout(timeout);

        // Then
        assert!(matches!(result, Err(MigrationError::InvalidLockTimeout(v)) if v == timeout));
    }

    const MIGRATION: &str = "use scylla_rs_migrate::{MigrationError, Session};\n\n\
        pub async fn up(session: &Session) -> Result<(), MigrationError> {\n    \
            execute(session, \"CREATE TABLE t (id int PRIMARY KEY)\").await\n}\n";

    #[rstest]
    #[case::reformatted("use scylla_rs_migrate::{MigrationError,Session};\npub async fn up(session:&Session)->Result<(),MigrationError>{execute(session,\"CREATE TABLE t (id int PRIMARY KEY)\").await}")]
    #[case::line_comment(&format!("// creates t\n{MIGRATION}"))]
    #[case::block_comment(&format!("/* creates t */\n{MIGRATION}"))]
    #[case::outer_doc_comment(&MIGRATION.replace("pub async fn up", "/// Creates t.\npub async fn up"))]
    #[case::inner_doc_comment(&format!("//! Migration that creates t.\n{MIGRATION}"))]
    #[case::block_doc_comment(&MIGRATION.replace("pub async fn up", "/** Creates t. */\npub async fn up"))]
    #[case::compact_punctuation(&MIGRATION.replace("session: &Session", "session:&Session"))]
    #[case::doc_comment_inside_function(&MIGRATION.replace("    execute(", "    /// inner doc\n    execute("))]
    fn checksum_ignores_formatting_and_comments(#[case] variant: &str) {
        // Given
        let original = compute_checksum(MIGRATION);

        // When
        let checksum = compute_checksum(variant);

        // Then
        assert_eq!(checksum, original, "variant: {variant}");
    }

    #[rstest]
    #[case::different_cql(&MIGRATION.replace("id int", "id uuid"))]
    #[case::renamed_identifier(&MIGRATION.replace("session", "s"))]
    #[case::added_attribute(&MIGRATION.replace("pub async fn up", "#[allow(unused)]\npub async fn up"))]
    #[case::added_statement(&MIGRATION.replace("    execute(", "    let _ = 1;\n    execute("))]
    #[case::changed_literal_spacing(&MIGRATION.replace("id int PRIMARY KEY", "id  int PRIMARY KEY"))]
    fn checksum_changes_with_code(#[case] variant: &str) {
        // Given
        let original = compute_checksum(MIGRATION);

        // When
        let checksum = compute_checksum(variant);

        // Then
        assert_ne!(checksum, original, "variant: {variant}");
    }

    #[rstest]
    #[case::and_vs_reference("fn f() { a && b }", "fn f() { a & &b }")]
    #[case::shift_vs_generics("fn f() { a << b }", "fn f() { a < <b }")]
    #[case::path_vs_colons("fn f() { a::b }", "fn f() { a: :b }")]
    #[case::range_inclusive_vs_assign("fn f() { a..=b }", "fn f() { a. .=b }")]
    #[case::arrow_vs_minus_greater("fn f() -> T {}", "fn f() - > T {}")]
    #[case::lifetime_vs_char("fn f<'a>() {}", "fn f<' a>() {}")]
    fn checksum_distinguishes_operators_from_separate_punctuation(#[case] a: &str, #[case] b: &str) {
        // Given
        let sources = (a, b);

        // When
        let checksums = (compute_checksum(sources.0), compute_checksum(sources.1));

        // Then
        assert_ne!(checksums.0, checksums.1, "{a:?} and {b:?} must not collide");
    }

    #[test]
    fn canonical_form_is_independent_of_spacing() {
        // Given
        let compact: TokenStream = "fn f<'a>(x:&'a [u8])->Vec<u8>{x.to_vec()}".parse().expect("valid tokens");
        let spaced: TokenStream = "fn f < 'a > ( x : & 'a [ u8 ] ) -> Vec < u8 > { x . to_vec ( ) }".parse().expect("valid tokens");

        // When
        let (mut a, mut b) = (String::new(), String::new());
        write_canonical(compact, &mut a);
        write_canonical(spaced, &mut b);

        // Then
        assert_eq!(a, b);
        assert_eq!(a, "fn f < 'a > ( x : & 'a [ u8 ] ) -> Vec < u8 > { x . to_vec ( ) } ");
    }

    #[test]
    fn checksum_of_unparseable_source_hashes_raw_bytes() {
        // Given
        let source = "fn broken( {";

        // When
        let (a, b) = (compute_checksum(source), compute_checksum("fn broken(  {"));

        // Then
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }
}
