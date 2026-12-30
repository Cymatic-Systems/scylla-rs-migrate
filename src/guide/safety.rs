//! # Safety mechanisms
//!
//! [`migrate`][crate::migrate] coordinates three independent safety checks before and
//! during a migration run. Each is designed to catch a different class of problem.
//!
//! ## Distributed lock
//!
//! Before running any migrations, `migrate` acquires a CAS (compare-and-swap) lock stored
//! in the `migrations_metadata` table of the metadata keyspace. The lock prevents concurrent migration runs
//! when multiple application instances start simultaneously, a common situation in rolling
//! deploys.
//!
//! **Guarantees:**
//!
//! - At most one instance holds the lock for a keyspace at a time. The lock is taken with a
//!   lightweight transaction (LWT) and identified by a random UUID, together with the
//!   holder's `host:pid` and the time it was taken.
//! - An instance that cannot take the lock gets
//!   [`MigrationError::LockNotAcquired`][crate::MigrationError::LockNotAcquired]
//!   immediately; the error names the current holder when it is known.
//! - The lock is released when the run ends, whether it succeeded or failed, and only by
//!   the instance that holds it.
//!
//! **Lock TTL:** The lock expires `schema_lock_timeout` seconds after it was taken, even if
//! its holder is still running. This is what lets the next instance proceed when a holder
//! crashes, so the TTL must be positive. It is not extended while migrations run: set it
//! longer than your longest expected migration run.
//!
//! **Caveat (slow holder):** If the lock holder is simply slow (not crashed), the TTL may
//! expire before it finishes. Another instance can then acquire the lock and both could
//! run migrations concurrently. The slow holder detects this when it records the schema
//! version and returns [`MigrationError::LockExpired`][crate::MigrationError::LockExpired],
//! but its migrations have already run. Set the TTL to a value that makes this scenario
//! practically impossible for your workload.
//!
//! **What to do on `LockNotAcquired`:** Another instance is currently running migrations.
//! The standard pattern is to wait and retry, or to skip migration and start serving (if
//! you can guarantee another instance will complete the run):
//!
//! ```rust,no_run
//! # use std::time::Duration;
//! # use scylla_rs_migrate::{migrate, MigrationError, Session};
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! # async fn start(session: Session, keyspace: &str) -> Result<(), MigrationError> {
//! loop {
//!     match migrate(&session, keyspace, 300, scylla_rs_migrate::METADATA_KEYSPACE, migrations::migrate_all).await {
//!         Ok(()) => break,
//!         Err(MigrationError::LockNotAcquired { .. }) => {
//!             tokio::time::sleep(Duration::from_secs(5)).await;
//!         }
//!         Err(e) => return Err(e),
//!     }
//! }
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! ## Schema hash
//!
//! After acquiring the lock, `migrate` takes a snapshot of the structure of the keyspace
//! (from `system_schema`) and compares it with the snapshot stored by the previous run.
//! A mismatch returns
//! [`MigrationError::SchemaMismatch`][crate::MigrationError::SchemaMismatch], listing what
//! differs (for example `added tables.users.columns.email`), and migrations do not run.
//!
//! **What is compared:** the structure of the keyspace's objects: tables and their columns
//! (name, type, key position, clustering order), materialized views, user-defined types,
//! secondary indexes, functions and aggregates. Keyspace replication and table options
//! (compaction, caching, TTL defaults, comments and so on) are not compared, so tuning them
//! does not stop migrations.
//!
//! **Purpose:** detect schema changes made outside the migration system. If a developer
//! runs manual DDL against the database, the hash will not match and the next migration
//! run will abort. This prevents the migration history from diverging silently from the
//! actual database state.
//!
//! **Common causes of `SchemaMismatch`:**
//!
//! - A developer ran manual DDL (`CREATE TABLE`, `ALTER TABLE`, etc.) directly against the
//!   database.
//! - Another tool modified the keyspace.
//! - A previous migration run was killed after a migration's DDL executed but before the
//!   migration and the schema were recorded. (A run that fails with an error still records
//!   the schema, so only a crash or kill leads here.)
//!
//! **Responding to `SchemaMismatch`:** Identify what changed outside the migration system.
//! You have two options:
//!
//! - **Revert the change:** undo the out-of-band DDL so the schema matches the stored
//!   snapshot again. `migrate` will then proceed normally on the next run.
//! - **Accept the change:** record the current schema as the expected one, with
//!   `scylla-rs-migrate accept-schema` or
//!   [`accept_current_schema`][crate::accept_current_schema]. Both take the migration lock
//!   and report the differences they accepted.
//!
//! **Caveat (timing window):** The schema check runs once after lock acquisition. If
//! another process makes a schema change between the check and when a migration's DDL
//! executes, that change will not be detected during this run. The next run will detect it.
//!
//! ## Automatic rollback
//!
//! If a migration's `up` function returns an error, [`run_migration`][crate::run_migration]
//! immediately calls `down` on the same migration before propagating the error. The
//! migration is not recorded in the metadata table, so the next run will attempt it again.
//!
//! **If `down` also fails:** the migration is recorded in the metadata table with
//! `status = 'FAILED'` and
//! [`MigrationError::RollbackFailed`][crate::MigrationError::RollbackFailed] is returned,
//! carrying both the `up` and the `down` error. Every subsequent run will return
//! [`MigrationError::PreviouslyFailedMigration`][crate::MigrationError::PreviouslyFailedMigration]
//! immediately rather than retrying. See [`guide::errors`][super::errors] for recovery steps.
//!
//! **DDL is not transactional:** ScyllaDB and Cassandra do not support transactional DDL.
//! If `up` runs three `CREATE TABLE` statements and the third fails, the first two tables
//! already exist. `down` must explicitly undo them. Write `down` defensively:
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
//! Reverse order matters: if `table_b` has a secondary index on `table_a`, dropping
//! `table_a` first may fail.
//!
//! **Failed migrations are retried (when rollback succeeds):** If `down` cleaned up
//! successfully, the migration is not recorded and the next `migrate` call will attempt
//! it again from a clean state. Write `up` idempotently where possible
//! (`CREATE TABLE IF NOT EXISTS`, `CREATE INDEX IF NOT EXISTS`, etc.) to make retries safe.
//! Cassandra 4 and later also accept `ALTER TABLE ... ADD IF NOT EXISTS`; ScyllaDB does not.
//!
//! ## Metadata storage and replication
//!
//! All migration metadata is stored in a dedicated keyspace, separate from your application
//! keyspace. The default name is `scylla_rs_migrate`; pass a custom name as the
//! `metadata_keyspace` argument to [`migrate`][crate::migrate] to isolate metadata for this
//! project on a shared cluster.
//!
//! **Warning: never change the metadata keyspace on an existing database.** The metadata
//! keyspace records which migrations have been applied. Switching to a different metadata
//! keyspace makes every migration appear unapplied. `migrate` will attempt to re-run them:
//! DDL guarded with `IF NOT EXISTS` will silently succeed, but any `up` step without that
//! guard (such as `ALTER TABLE ... ADD column`) will fail because the schema already exists.
//! When `up` fails, `down` runs and may permanently drop schema objects that were created
//! by the previous successful run. If you need to migrate to a custom metadata keyspace,
//! insert the existing migration records manually into the new keyspace before switching.
//!
//! Three tables are used:
//!
//! | Table | Columns |
//! |---|---|
//! | `migrations` | `ks, name, checksum, status, applied_at, schema_snapshot` |
//! | `migrations_metadata` | `ks, schema_version, schema_snapshot, locked_by, locked_by_host, locked_at` |
//! | `library_version` | `singleton, scylla_rs_migrate_metadata_version` |
//!
//! `migrations` has one row per recorded migration (applied or failed) per managed keyspace. Its
//! `schema_snapshot` is the schema version right after that migration completed, useful
//! for auditing what the schema looked like at each step. `migrations_metadata` has one
//! row per managed keyspace, holding the lock and the expected schema: its version and the
//! snapshot used to describe differences.
//! `library_version` has a single row that tracks the library's own internal metadata
//! schema version; it is managed automatically and should not be modified manually.
//!
//! **Replication:** The library never creates your application keyspace; create it, with
//! the replication your cluster needs, before the first `migrate`. If the metadata keyspace
//! does not exist, it is created with the same replication as the application keyspace.
//! To give it different settings, create it yourself beforehand; an existing metadata
//! keyspace is never altered.
//!
//! **ScyllaDB tablets:** the migration lock uses lightweight transactions, which ScyllaDB
//! versions with tablets may not support on tablet-based keyspaces. The metadata keyspace
//! the library creates has tablets disabled. If you create it yourself on ScyllaDB, add
//! `AND tablets = {'enabled': false}` to its `CREATE KEYSPACE` statement.
//!
//! **Consistency:** Reads and writes of the metadata tables use the session's
//! [`MetadataConsistency`][crate::MetadataConsistency]:
//!
//! | Setting | Consistency | Serial consistency (lock) |
//! |---|---|---|
//! | `Quorum` (default) | `QUORUM` | `SERIAL` |
//! | `LocalQuorum` | `LOCAL_QUORUM` | `LOCAL_SERIAL` |
//!
//! `Quorum` makes the lock hold across datacenters, but every run needs a majority of all
//! replicas. `LocalQuorum` only involves the local datacenter, so it keeps working when
//! another datacenter is unreachable, but the lock only excludes instances in the same
//! datacenter: use it only if every instance that runs migrations is in one datacenter.
//! Choose it with [`Session::with_metadata_consistency`][crate::Session::with_metadata_consistency]
//! or the CLI's `--metadata-consistency` flag (`SCYLLA_METADATA_CONSISTENCY`).
//!
//! The schema version can only be written by the current lock holder. Migration execution
//! uses whatever consistency the passed [`Session`][crate::Session] is configured with.
//!
//! **Keyspace isolation:** Each managed keyspace has its own row in `migrations` and
//! `migrations_metadata`. Lock acquisition for keyspace A does not affect keyspace B.
