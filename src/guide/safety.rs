//! # Safety mechanisms
//!
//! [`migrate`][crate::migrate] coordinates three independent safety checks before and
//! during a migration run. Each is designed to catch a different class of problem.
//!
//! ## Distributed lock
//!
//! Before running any migrations, `migrate` acquires a CAS (compare-and-swap) lock stored
//! in `scylla_rs_migrate.migrations_metadata`. The lock prevents concurrent migration runs
//! when multiple application instances start simultaneously, a common situation in rolling
//! deploys.
//!
//! **How it works:**
//!
//! 1. A fresh UUID is generated and written with LWT:
//!    `SET locked_by = <uuid>, locked_by_host = <host:pid>, locked_at = now() WHERE ks = ? IF locked_by = NULL`.
//! 2. If the write succeeds (the IF condition was true), the lock is held.
//! 3. If the write fails, another instance holds the lock and
//!    [`migrate`][crate::migrate] returns
//!    [`MigrationError::LockNotAcquired`][crate::MigrationError::LockNotAcquired]
//!    immediately.
//! 4. After migrations complete (or on any error), the lock is released with another LWT:
//!    `SET locked_by = NULL, locked_by_host = NULL, locked_at = NULL WHERE ks = ? IF locked_by = <uuid>`.
//!
//! **Lock TTL:** The lock row has a TTL equal to the `schema_lock_timeout` argument passed
//! to `migrate`. If the lock holder crashes, the TTL ensures the lock eventually expires
//! and the next instance can proceed. Set the TTL generously, longer than your longest
//! expected migration run.
//!
//! **Caveat (slow holder):** If the lock holder is simply slow (not crashed), the TTL may
//! expire before it finishes. Another instance will then acquire the lock and both could
//! run migrations concurrently. Set the TTL to a value that makes this scenario
//! practically impossible for your workload.
//!
//! **What to do on `LockNotAcquired`:** Another instance is currently running migrations.
//! The standard pattern is to wait and retry, or to skip migration and start serving (if
//! you can guarantee another instance will complete the run):
//!
//! ```rust,ignore
//! loop {
//!     match migrate(&session, keyspace, 300, scylla_rs_migrate::METADATA_KEYSPACE, migrations::migrate_all).await {
//!         Ok(()) => break,
//!         Err(MigrationError::LockNotAcquired) => {
//!             tokio::time::sleep(Duration::from_secs(5)).await;
//!         }
//!         Err(e) => return Err(e),
//!     }
//! }
//! ```
//!
//! ## Schema hash
//!
//! After acquiring the lock, `migrate` computes a SHA-256 hash of the current keyspace
//! schema (all tables, views, types, indexes, functions, and aggregates from
//! `system_schema`) and compares it against the hash stored after the previous successful
//! run. A mismatch returns
//! [`MigrationError::SchemaMismatch`][crate::MigrationError::SchemaMismatch] and
//! migrations do not run.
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
//!   migration and the hash were recorded. (A run that fails with an error still records
//!   the hash, so only a crash or kill leads here.)
//!
//! **Responding to `SchemaMismatch`:** Identify what changed outside the migration system.
//! You have two options:
//!
//! - **Revert the change:** undo the out-of-band DDL so the schema matches the stored
//!   hash again. `migrate` will then proceed normally on the next run.
//! - **Accept the change as the new baseline:** compute the current schema UUID with
//!   [`metadata::common::compute_current_schema_uuid`][crate::metadata::common::compute_current_schema_uuid]
//!   and write it to `migrations_metadata`:
//!
//!   ```rust,ignore
//!   let uuid = scylla_rs_migrate::metadata::common::compute_current_schema_uuid(&session, "my_keyspace").await?;
//!   session.query_unpaged(
//!       "UPDATE scylla_rs_migrate.migrations_metadata SET schema_version = ? WHERE ks = ?",
//!       (uuid, "my_keyspace"),
//!   ).await?;
//!   ```
//!
//!   There is no CLI command for this operation; it requires a small Rust program or a
//!   direct CQL statement with the UUID value.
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
//! `status = 'FAILED'` and the error from `down` is returned. The original error from
//! `up` is lost; log it before returning if you need it for diagnostics. Every subsequent
//! run will return
//! [`MigrationError::PreviouslyFailedMigration`][crate::MigrationError::PreviouslyFailedMigration]
//! immediately rather than retrying. See [`guide::errors`][super::errors] for recovery steps.
//!
//! **DDL is not transactional:** ScyllaDB and Cassandra do not support transactional DDL.
//! If `up` runs three `CREATE TABLE` statements and the third fails, the first two tables
//! already exist. `down` must explicitly undo them. Write `down` defensively:
//!
//! ```rust,ignore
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
//! (`CREATE TABLE IF NOT EXISTS`, `ALTER TABLE ... ADD COLUMN IF NOT EXISTS`, etc.) to
//! make retries safe.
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
//! | `migrations_metadata` | `ks, schema_version, locked_by, locked_by_host, locked_at` |
//! | `library_version` | `singleton, scylla_rs_migrate_metadata_version` |
//!
//! `migrations` has one row per applied migration per managed keyspace. `schema_snapshot`
//! is a UUID derived from the live schema immediately after that migration completed,
//! useful for auditing what the schema looked like at each step.
//! `library_version` has a single row that tracks the library's own internal metadata
//! schema version; it is managed automatically and should not be modified manually.
//!
//! **Replication:** All tables are created with `SimpleStrategy, replication_factor = 1`.
//! For multi-node production clusters this means metadata lives on a single replica. If
//! that node is unavailable, `migrate` will fail. After first run, consider manually
//! altering replication to match your cluster's topology:
//!
//! ```cql
//! ALTER KEYSPACE scylla_rs_migrate
//!     WITH replication = {'class': 'NetworkTopologyStrategy', 'dc1': 3};
//! ```
//!
//! Replace `scylla_rs_migrate` with your custom metadata keyspace name if applicable.
//!
//! **Consistency:** All reads and writes of the metadata tables use `Consistency::Quorum`,
//! and the lightweight transactions (lock, unlock and the schema version write) use
//! `SerialConsistency::Serial`, so the lock holds across datacenters. The schema version
//! can only be written by the current lock holder. Migration execution uses whatever
//! consistency the passed [`Session`][crate::Session] is configured with.
//!
//! **Keyspace isolation:** Each managed keyspace has its own row in `migrations` and
//! `migrations_metadata`. Lock acquisition for keyspace A does not affect keyspace B.
