//! Schema migration library for ScyllaDB and Apache Cassandra using Rust migration scripts.
//!
//! Each migration is an async Rust function, giving you the full language for data
//! backfills, conditional logic, and multi-step transformations, not just DDL strings.
//! The library handles distributed coordination (CAS lock), schema drift detection
//! (hash verification), source integrity (checksums), and automatic rollback on failure.
//!
//! # Quick start
//!
//! ```rust,no_run
//! // src/migrations/v20241120153000_create_users.rs
//! use scylla_rs_migrate::{execute_statements, MigrationError, Session};
//!
//! pub async fn up(session: &Session) -> Result<(), MigrationError> {
//!     execute_statements(session, "CREATE TABLE users (id uuid PRIMARY KEY)").await
//! }
//!
//! pub async fn down(session: &Session) -> Result<(), MigrationError> {
//!     execute_statements(session, "DROP TABLE users").await
//! }
//! ```
//!
//! ```rust,ignore
//! // src/migrations/mod.rs
//! scylla_rs_migrate::define_migrations![v20241120153000_create_users];
//! ```
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{migrate, MigrationError, Session};
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! # async fn start(session: Session) -> Result<(), MigrationError> {
//! // at startup, before serving requests
//! migrate(&session, "my_keyspace", 300, scylla_rs_migrate::METADATA_KEYSPACE, crate::migrations::migrate_all).await?;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! See [`guide::getting_started`] for the complete setup including a standalone migration
//! binary.
//!
//! # Guides
//!
//! | Guide | Contents |
//! |---|---|
//! | [`guide::getting_started`] | Full setup: writing, registering, and running migrations |
//! | [`guide::existing_databases`] | Adopting an existing schema: dump, write initial migration, baseline |
//! | [`guide::best_practices`] | Self-contained scripts, defensive `down`, idempotent `up`, immutability |
//! | [`guide::define_migrations`] | The macro: explicit list vs discovery mode, naming, what gets generated |
//! | [`guide::safety`] | Distributed lock, schema hash, automatic rollback, consistency |
//! | [`guide::migration_integrity`] | Checksums: what is detected, `ChecksumMismatch`, `revalidate` |
//! | [`guide::incremental_builds`] | Discovery mode: why new files need a rebuild and how to trigger it |
//! | [`guide::cli`] | CLI reference: `add`, `run`, `rollback`, `baseline`, `status`, `accept-schema`, `revalidate`, `revalidate-all` |
//! | [`guide::errors`] | Every [`MigrationError`] variant: cause and response |

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod guide;
mod helpers;
pub mod metadata;
pub mod migration;
pub mod scylla_session_wrapper;

#[cfg(feature = "cli")]
#[cfg_attr(docsrs, doc(cfg(feature = "cli")))]
pub mod cli;

pub use scylla_rs_migrate_macros::define_migrations;
pub use scylla_rs_migrate_macros::template;
pub use metadata::common::get_executed_migrations;
pub use metadata::migration_errors::MigrationError;
pub use metadata::{MetadataConsistency, METADATA_KEYSPACE};
pub use migration::{
    accept_current_schema, baseline_failed_migration, baseline_migration, check_missing_migrations, compute_checksum, execute_statements,
    get_pending_migrations, migrate, migrate_partial, revalidate_migration, rollback,
    rollback_migration, run_migration,
};
pub use scylla_session_wrapper::Session;
