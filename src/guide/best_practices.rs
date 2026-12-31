//! # Best practices
//!
//! Guidance for writing migrations that stay correct and maintainable over time.
//!
//! ## Keep migrations self-contained
//!
//! A migration file must not call functions or use types from your application code; only
//! the standard library, the Scylla driver, and `scylla_rs_migrate` itself.
//!
//! **Why this matters:** migrations are permanent, append-only records. If a migration calls
//! an application helper, that helper will inevitably be refactored, renamed, or deleted.
//! When the binary is rebuilt, the migration's compiled behavior silently changes, or
//! worse, it no longer compiles. Because the checksum only covers the source of the migration
//! file itself, changes to any code it calls are invisible to the integrity check.
//!
//! This is especially important for data backfills that use domain logic:
//!
//! ```rust,no_run
//! # mod auth { pub fn hash_password(plain_text: &str) -> String { plain_text.to_owned() } }
//! # use scylla_rs_migrate::{MigrationError, Session};
//! // BAD: calls application code (behavior changes silently if hash_password is updated)
//! use crate::auth::hash_password;
//!
//! pub async fn up(session: &Session) -> Result<(), MigrationError> {
//!     // ... loop over users and call hash_password(plain_text) ...
//! #   Ok(())
//! }
//! # fn main() {}
//! ```
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{MigrationError, Session};
//! // GOOD: logic is inlined and frozen at the time the migration was written
//! pub async fn up(session: &Session) -> Result<(), MigrationError> {
//!     // ... loop over users, inline the hashing algorithm here ...
//! #   Ok(())
//! }
//! ```
//!
//! If you find yourself needing to share logic between a migration and the application, copy
//! it into the migration file and treat that copy as frozen. The application version can
//! evolve independently without affecting the migration.
//!
//! ## Write `down` defensively
//!
//! ScyllaDB and Cassandra do not support transactional DDL. If `up` runs three
//! `CREATE TABLE` statements and the third fails, the first two already exist. `down` must
//! explicitly undo all of them, in reverse order, using `IF EXISTS` guards:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{execute_statements, MigrationError, Session};
//! pub async fn down(session: &Session) -> Result<(), MigrationError> {
//!     execute_statements(
//!         session,
//!         "DROP TABLE IF EXISTS table_c;
//!          DROP TABLE IF EXISTS table_b;
//!          DROP TABLE IF EXISTS table_a",
//!     )
//!     .await
//! }
//! ```
//!
//! Reverse order matters: a table cannot be dropped while a materialized view still depends
//! on it, and a user-defined type cannot be dropped while a table still uses it.
//!
//! ## Write `up` idempotently where possible
//!
//! A migration whose `up` fails is not recorded when its `down` succeeds, so the next
//! `migrate` call retries it from the start. (If `down` fails too, it is recorded as
//! `FAILED` and needs manual attention instead.) The retry begins from a clean slate only if
//! `down` undid everything `up` did; writing
//! `up` with `IF NOT EXISTS` guards adds a second layer of safety:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{execute_statements, MigrationError, Session};
//! # async fn up(session: &Session) -> Result<(), MigrationError> {
//! execute_statements(
//!     session,
//!     "CREATE TABLE IF NOT EXISTS users (id uuid PRIMARY KEY);
//!      ALTER TABLE users ADD email text",  // ALTER is not idempotent; wrap in up/down carefully
//! )
//! .await
//! # }
//! ```
//!
//! Note that `ALTER TABLE ... ADD` is not idempotent on ScyllaDB: adding a column that
//! already exists is an error. (Cassandra 4 and later accept `ALTER TABLE ... ADD IF NOT
//! EXISTS`.) For `ALTER` statements, rely on `down` cleaning up and retry safety rather than
//! trying to make `up` idempotent.
//!
//! ## Never edit an applied migration
//!
//! Once a migration has been applied to any database (including a local development
//! environment), treat the file as immutable. The stored checksum will not match and every
//! subsequent `migrate` call will return
//! [`MigrationError::ChecksumMismatch`][crate::MigrationError::ChecksumMismatch].
//!
//! To correct a mistake in an already-applied migration, write a new migration that makes
//! the correction. See [`guide::migration_integrity`][super::migration_integrity] for the
//! only exception: cosmetic changes (reformatting, comments) can be revalidated with
//! `scylla-rs-migrate revalidate`.
