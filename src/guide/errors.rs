//! # Error reference
//!
//! All fallible operations in this library return
//! [`MigrationError`][crate::MigrationError]. This page describes every variant: what
//! triggers it and how to respond.
//!
//! No variant is recoverable within a single `migrate` call; all are fatal to the
//! migration run. The calling application should decide whether to retry or abort startup.
//!
//! ## `MetadataSchemaVersionTooNew { stored, supported }`
//!
//! The metadata schema version stored in the database is higher than this version of the
//! library supports.
//!
//! **Cause:** The database was previously used with a newer version of `scylla-rs-migrate`
//! that made schema changes to the metadata tables. The currently running version does not
//! know about those changes and cannot safely operate.
//!
//! **Response:** Upgrade the library to at least the version that introduced metadata schema
//! version `stored`. Downgrading the library after a metadata schema upgrade is not
//! supported.
//!
//! ## `LockNotAcquired`
//!
//! Another application instance holds the distributed migration lock.
//!
//! **Cause:** Two instances called [`migrate`][crate::migrate] at the same time (e.g. a
//! rolling deploy) and this instance lost the CAS race.
//!
//! **Response:** Wait and retry, or assume the other instance will complete the run and
//! proceed without migrating. See [`guide::safety`][super::safety] for a retry example.
//!
//! ## `LockExpired`
//!
//! The migration lock was no longer held when the run tried to record the new schema
//! version.
//!
//! **Cause:** The run took longer than the lock TTL (`schema_lock_timeout`), so the lock
//! expired and another instance may have acquired it and run migrations concurrently.
//!
//! **Response:** Check the migration status and schema before retrying, and raise the lock
//! TTL above the duration of your longest migration run.
//!
//! ## `InvalidLockTimeout(secs)`
//!
//! The lock TTL passed to [`migrate`][crate::migrate] (or `lock_timeout_secs` in the CLI
//! config) is out of range. It must be positive, because a CQL TTL of 0 means "never
//! expires", which would leave the lock held forever if the holder crashed. It also cannot
//! exceed the largest TTL CQL accepts.
//!
//! ## `InvalidEnvironmentVariable { name, value }`
//!
//! [`cli::dispatch`][crate::cli::dispatch] found an unusable value in `SCYLLA_MIGRATE_LIMIT`
//! or `SCYLLA_ROLLBACK_COUNT`: either not a non-negative integer, or both variables set at
//! once.
//!
//! ## `SchemaMismatch`
//!
//! The live keyspace schema differs from the hash stored after the last migration run.
//!
//! **Cause:** Schema was changed outside the migration system (manual DDL, another tool)
//! since the last run. Can also occur if a previous run was killed after DDL executed but
//! before the hash was updated.
//!
//! **Response:** Identify the out-of-band change. If it is intentional and correct, reseed
//! the stored hash by running migrations against a database in the intended state, or
//! update `scylla_rs_migrate.migrations_metadata` manually. See
//! [`guide::safety`][super::safety].
//!
//! ## `ChecksumMismatch(tag)`
//!
//! The source of migration `tag` has changed since it was applied.
//!
//! **Cause:** The migration file was edited after the migration ran. The hash embedded in
//! the current binary does not match the hash stored in the database.
//!
//! **Response:** Determine whether the change was intentional. If cosmetic, use
//! `scylla-rs-migrate revalidate`. If semantic, write a new migration instead. See
//! [`guide::migration_integrity`][super::migration_integrity].
//!
//! ## `PreviouslyFailedMigration(tag)`
//!
//! A migration's `up` function failed and its `down` function also failed on a previous run.
//!
//! **Cause:** On a prior run, `up` returned an error. The library attempted to roll back by
//! calling `down`, but `down` also returned an error. Because the database was left in an
//! unknown partial state, the migration was recorded with `status = 'FAILED'` in the
//! metadata table. Every subsequent run will return this error immediately rather than
//! retrying a migration whose preconditions are unknown.
//!
//! **Response:** This requires manual intervention:
//!
//! 1. Inspect the database and determine what `up` did before it failed: which tables,
//!    columns, or rows were created or modified.
//! 2. Manually undo those changes to restore the database to its pre-migration state.
//! 3. Delete the `FAILED` row from the metadata table:
//!    ```cql
//!    DELETE FROM scylla_rs_migrate.migrations
//!    WHERE ks = 'my_keyspace' AND name = 'v202411201530_create_users';
//!    ```
//! 4. Fix the `up` and `down` functions so they are robust against partial execution, then
//!    re-deploy.
//!
//! Write `down` defensively (see [`guide::best_practices`][super::best_practices]) to avoid
//! this situation: `down` should handle the case where `up` only partially completed.
//!
//! ## `MissingMigration(tag)`
//!
//! A migration recorded in the database has no corresponding entry in the current binary.
//!
//! **Cause:** A migration file was renamed or deleted after the migration was applied.
//! Because [`define_migrations!`][crate::define_migrations] generates a fixed list of tags
//! at compile time, any tag present in the database but absent from the binary triggers this
//! error. The check runs at the start of the generated `migrate_all`, before any `up`
//! function executes.
//!
//! **Response:** Identify the migration that was removed or renamed.
//!
//! - **Renamed:** add the original name back (or update the stored tag in the database to
//!   match the new name). Migration tags are identifiers, not display strings; changing
//!   the filename is a rename.
//! - **Deleted:** if the migration has been applied to production databases, it cannot
//!   simply be removed. Write a new migration that undoes the original one, or manually
//!   remove the row from `scylla_rs_migrate.migrations` if you are certain the schema
//!   change has been reverted by other means.
//!
//! ## `OutOfOrder { tag, applied_after }`
//!
//! A migration that sorts earlier in the sequence was run after one that sorts later.
//!
//! **Cause:** A new migration file was added with a timestamp or name that falls before an
//! already-applied migration. For example, adding `v202411201000_backfill` after
//! `v202411201530_create_users` has already been applied. Because migrations run in
//! lexicographic tag order, this new file would execute before the existing one, inserting
//! it into the middle of an already-committed sequence.
//!
//! **Response:** Do not reorder the existing sequence. Instead, add the new migration with
//! a timestamp that comes after the latest applied migration. If the work truly must precede
//! some future migration, that ordering should be enforced by the application logic inside
//! `up`, not by the filename.
//!
//! ## `MigrationNotFound(tag)`
//!
//! A revalidation was attempted for a migration that has never been applied.
//!
//! **Cause:** `scylla-rs-migrate revalidate <name>` was called but `name` has no row in
//! `scylla_rs_migrate.migrations` for the given keyspace.
//!
//! **Response:** Verify the migration name and keyspace are correct. Revalidation cannot
//! create new migration records.
//!
//! ## `QueryError`
//!
//! A CQL statement failed to execute.
//!
//! **Cause:** Any error returned by `session.query_unpaged()` or `session.execute()`.
//! Common causes: syntax error in a CQL statement, table or column does not exist,
//! type mismatch in a bound parameter.
//!
//! **Response:** Inspect the inner [`ExecutionError`][scylla::errors::ExecutionError] for
//! the specific CQL error. Fix the migration's `up` or `down` function.
//!
//! ## `PrepareError`
//!
//! A CQL statement failed to prepare.
//!
//! **Cause:** This most commonly comes from the library's own internal metadata queries
//! (which use prepared statements internally). Common causes: connectivity issues,
//! permissions preventing access to the `scylla_rs_migrate` keyspace, or the metadata
//! tables being in an unexpected state.
//!
//! If you are calling `session.prepare()` directly inside your own `up`/`down` functions,
//! note that DDL statements (`CREATE TABLE`, `ALTER TABLE`, etc.) should not be prepared;
//! use `session.query_unpaged()` or [`execute_statements`][crate::execute_statements]
//! instead.
//!
//! ## `KeyspaceNotFound`
//!
//! The keyspace passed to `migrate` does not appear in `system_schema.keyspaces`.
//!
//! **Cause:** This should not normally occur because `migrate` creates the keyspace via
//! `CREATE KEYSPACE IF NOT EXISTS` during setup. If it does occur, it indicates a
//! permissions issue or a race with another operation that dropped the keyspace.
//!
//! ## `InvalidMigrationData`
//!
//! A metadata table row is missing or malformed.
//!
//! **Cause:** The `scylla_rs_migrate.migrations_metadata` row for the keyspace is absent
//! or a column returned an unexpected type. This can occur if the metadata tables are
//! modified manually or if two instances race during initial setup.
//!
//! ## `InvalidSchemaUuid`
//!
//! The schema hash could not be converted to a UUID.
//!
//! **Cause:** Internal error. The first 16 bytes of a SHA-256 hash are used to construct
//! a UUID; this conversion should never fail. If you encounter this error, please report
//! it as a bug.
//!
//! ## `UnableToSerializeSchema`
//!
//! The schema data returned from `system_schema` could not be serialised to JSON.
//!
//! **Cause:** Internal error during schema hash computation. If you encounter this, please
//! report it as a bug.
//!
//! ## `PotentiallyUnmanagedKeyspace { keyspace, metadata_keyspace }`
//!
//! The application keyspace already has tables, but the metadata keyspace has no recorded
//! migrations for it.
//!
//! **Cause:** One of these two situations:
//!
//! - **Wrong metadata keyspace:** migrations that were previously run against `keyspace` using a
//!   different `metadata_keyspace`. Pointing [`migrate`][crate::migrate] at the same
//!   application keyspace with a fresh (empty) metadata keyspace would cause all migrations to
//!   replay. For non-idempotent steps (such as `ALTER TABLE ... ADD column`) this would
//!   fail mid-migration, trigger automatic rollback, and potentially drop schema objects
//!   that were created by the original run.
//! - **Unmanaged schema:** the keyspace was created and populated outside this library and
//!   is being brought under management for the first time.
//!
//! **Response:**
//!
//! - If you changed `metadata_keyspace` by mistake, revert it to the original value.
//! - If you intentionally moved to a new metadata keyspace, copy the existing migration
//!   records from the old metadata keyspace into the new one before running `migrate`.
//! - If you are adopting an existing unmanaged schema, use `scylla-rs-migrate baseline`
//!   to record all existing migrations as applied without re-running them. See
//!   [`guide::existing_databases`][super::existing_databases] for the full workflow.
//!
//! ## `InvalidMetadataKeyspace(name)`
//!
//! The metadata keyspace name passed to [`migrate`][crate::migrate] or
//! [`revalidate_migration`][crate::revalidate_migration] contains characters that are not
//! permitted.
//!
//! **Cause:** Only ASCII letters, digits, and underscores are allowed in the metadata
//! keyspace name. The restriction exists because the name is interpolated directly into CQL
//! format strings; anything else would be a CQL injection risk.
//!
//! **Response:** Use only `[a-zA-Z0-9_]` characters. The default
//! [`METADATA_KEYSPACE`][crate::METADATA_KEYSPACE] (`scylla_rs_migrate`) always passes
//! this check.
//!
//! ## Driver errors (`NewSessionError`, `UseKeyspaceError`, `MetadataError`, `IntoRowsResultError`, `RowsError`, `MaybeFirstRowError`)
//!
//! These wrap errors from the underlying Scylla driver. Common causes:
//!
//! - `NewSessionError`: could not connect to any node at the given URI. Check the address
//!   and that the node is reachable.
//! - `UseKeyspaceError`: the `USE <keyspace>` statement failed. Check permissions.
//! - `MetadataError`: the driver failed to fetch or parse cluster metadata from
//!   `system_schema`. Can occur transiently during node restarts.
//! - `IntoRowsResultError` / `RowsError` / `MaybeFirstRowError`: unexpected result shape
//!   from a metadata query. Likely caused by a schema mismatch between the driver and
//!   cluster, or by manual modification of the metadata tables.
