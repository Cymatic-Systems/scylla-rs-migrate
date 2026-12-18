//! # Adopting an existing database
//!
//! If you are adding `scylla-rs-migrate` to a project that already has a live ScyllaDB or
//! Cassandra schema, calling [`migrate`][crate::migrate] directly will return
//! [`MigrationError::PotentiallyUnmanagedKeyspace`][crate::MigrationError::PotentiallyUnmanagedKeyspace].
//! This guard exists to prevent the library from replaying migrations against a schema that
//! was created outside its control, which could corrupt the database.
//!
//! The adoption process has three steps.
//!
//! ## Step 1: Dump the existing schema
//!
//! Use `cqlsh` to export the current schema as CQL DDL:
//!
//! ```bash
//! cqlsh -e "DESCRIBE KEYSPACE my_app" > schema.cql
//! ```
//!
//! This outputs all `CREATE TABLE`, `CREATE TYPE`, `CREATE INDEX`, and
//! `CREATE MATERIALIZED VIEW` statements in the correct dependency order.
//!
//! ## Step 2: Write the initial migration
//!
//! Create a migration file whose `up` function runs the dumped DDL and whose `down`
//! function drops everything it created:
//!
//! ```rust,no_run
//! // src/migrations/v20241210000000_initial_schema.rs
//! use scylla_rs_migrate::{execute_statements, MigrationError, Session};
//!
//! pub async fn up(session: &Session) -> Result<(), MigrationError> {
//!     execute_statements(
//!         session,
//!         "CREATE TYPE address (street text, city text, zip text);
//!          CREATE TABLE users (id uuid PRIMARY KEY, email text, address frozen<address>);
//!          CREATE TABLE orders (id uuid PRIMARY KEY, user_id uuid, total decimal)",
//!     )
//!     .await
//! }
//!
//! pub async fn down(session: &Session) -> Result<(), MigrationError> {
//!     execute_statements(
//!         session,
//!         "DROP TABLE IF EXISTS orders;
//!          DROP TABLE IF EXISTS users;
//!          DROP TYPE IF EXISTS address",
//!     )
//!     .await
//! }
//! ```
//!
//! Register it in `mod.rs`:
//!
//! ```rust,ignore
//! scylla_rs_migrate::define_migrations![v20241210000000_initial_schema];
//! ```
//!
//! ## Step 3: Run `baseline`
//!
//! `baseline` reads the migration files from disk, computes their checksums, and records
//! them as `APPLIED` in the metadata table **without executing their `up` functions**.
//! The schema already exists, so there is nothing to run.
//!
//! ```bash
//! scylla-rs-migrate baseline \
//!     --keyspace my_app \
//!     --path src/migrations
//! ```
//!
//! If the directory already holds more than one migration, pass `--to <name>` with the last
//! migration that matches the live database; later ones are left pending and run normally.
//!
//! After this completes, calling [`migrate`][crate::migrate] will see all those migrations
//! as already applied and skip them. Any new migration files added after this point will
//! run normally on the next deploy.
//!
//! ## From this point on
//!
//! Write new migrations as usual. The initial schema migration acts as a frozen snapshot of
//! what the database looked like before migration management began. Future migrations build
//! on top of it.
//!
//! Because the initial migration's `up` was never actually executed against the live
//! database, keep it accurate. If the schema drifts from what `up` describes, the `down`
//! function will not clean up correctly if rollback is ever needed.
