//! # CLI reference
//!
//! The `scylla-rs-migrate` CLI tool provides commands for scaffolding migrations, running
//! and rolling them back, adopting an existing database, showing the recorded state, and
//! maintaining checksums and the recorded schema.
//!
//! ## Installation
//!
//! ```bash
//! cargo install scylla-rs-migrate --features cli
//! ```
//!
//! ## Connection flags
//!
//! Every command that talks to the database takes the same connection flags, each of which
//! can also be set through an environment variable. Run `scylla-rs-migrate <command> --help`
//! for the full list; the main ones are:
//!
//! | Flag | Environment variable | Default |
//! |---|---|---|
//! | `--uri` | `SCYLLA_URI` | `localhost:9042` |
//! | `--keyspace` | `SCYLLA_KEYSPACE` | (required) |
//! | `--user` / `--password` | `SCYLLA_USER` / `SCYLLA_PASSWORD` | (none) |
//! | `--metadata-keyspace` | `SCYLLA_METADATA_KEYSPACE` | `scylla_rs_migrate` |
//! | `--metadata-consistency` | `SCYLLA_METADATA_CONSISTENCY` | `quorum` |
//! | `--lock-timeout-secs` | `SCYLLA_LOCK_TIMEOUT_SECS` | `300` |
//!
//! The same flags make up [`cli::Config`][crate::cli::Config], so a migration binary that
//! flattens it into its own arguments accepts them too. See
//! [`guide::safety`][super::safety] for what `--metadata-consistency` changes.
//!
//! ## `add`: scaffold a new migration file
//!
//! ```bash
//! scylla-rs-migrate add <name> [--path <dir>]
//! ```
//!
//! Creates a migration file named `v{UTC timestamp}_{name}.rs` and, if `mod.rs` uses
//! explicit list mode, inserts the new entry in sorted order. `name` may contain lowercase
//! letters, digits and underscores. An existing file is never overwritten.
//!
//! **Example:**
//!
//! ```bash
//! scylla-rs-migrate add create_users
//! # Created src/migrations/v20241120153000_create_users.rs
//! # Updated src/migrations/mod.rs (added v20241120153000_create_users)
//! ```
//!
//! The generated file contains `up` and `down` stubs:
//!
//! ```rust,no_run
//! use scylla_rs_migrate::{MigrationError, Session};
//!
//! pub async fn up(_session: &Session) -> Result<(), MigrationError> {
//!     Ok(())
//! }
//!
//! pub async fn down(_session: &Session) -> Result<(), MigrationError> {
//!     Ok(())
//! }
//! ```
//!
//! **Options:**
//!
//! | Flag | Default | Description |
//! |---|---|---|
//! | `--path <dir>` | `src/migrations` | Directory to create the file in |
//!
//! **behavior with `mod.rs`:**
//!
//! - **Explicit list mode** (`define_migrations![...]`): the new module name is inserted in
//!   lexicographic sort order. The existing list is preserved; only the new entry is added.
//! - **Discovery mode** (`define_migrations!("...")`): the file is created but `mod.rs` is
//!   not modified. A note is printed explaining that the file will be picked up on the next
//!   clean build (or with a `build.rs`; see [`guide::incremental_builds`][super::incremental_builds]).
//! - **No `mod.rs`**: the file is created and nothing else happens.
//! - **`mod.rs` exists but has no `define_migrations!` invocation**: the file is created
//!   and `mod.rs` is left untouched.
//! - **Multiple `define_migrations!` invocations**, or the module is already listed: error;
//!   nothing is created or modified.
//!
//! ## `run`: run pending migrations
//!
//! ```bash
//! scylla-rs-migrate run --keyspace <ks> [connection flags] [--bin <name>] [--limit <n>]
//! ```
//!
//! Invokes `cargo run --bin <bin> --` with the connection flags passed as the environment
//! variables listed under [connection flags](#connection-flags). Requires a migration binary in your project (see
//! [`guide::getting_started`][super::getting_started]).
//!
//! **Example:**
//!
//! ```bash
//! scylla-rs-migrate run --keyspace my_app
//! scylla-rs-migrate run --keyspace my_app --uri scylla.internal:9042 --user admin --password secret
//! scylla-rs-migrate run --keyspace my_app --limit 1   # apply only the next pending migration
//! ```
//!
//! | Flag | Default |
//! |---|---|
//! | `--bin <name>` | `migrate` |
//! | `--limit <n>` | (none, applies all) |
//!
//! When `--limit N` is set, the tool passes `SCYLLA_MIGRATE_LIMIT=N` to the migration
//! binary, and [`cli::dispatch`][crate::cli::dispatch] uses it to apply only the next `N`
//! pending migrations. The variable is **set on the subprocess**, not read by the CLI tool
//! itself; there is no env var shorthand for `--limit`. See
//! [`guide::getting_started`][super::getting_started] for the binary setup.
//!
//! The `run` command is a thin wrapper; the actual migration logic runs inside your
//! project's binary. Exit codes from the binary are forwarded.
//!
//! ## `baseline`: mark migrations as applied without running them
//!
//! ```bash
//! scylla-rs-migrate baseline --keyspace <ks> [connection flags] [--path <dir>] [--to <name>] [--overwrite-failed]
//! ```
//!
//! Scans `--path` for migration files, computes their checksums, and records each one up to
//! and including `--to` as `APPLIED` in the metadata table without executing any `up`
//! function. Already-applied migrations are skipped, and a migration recorded as `FAILED`
//! stops the command with `PreviouslyFailedMigration`, unless `--overwrite-failed` is given
//! after its changes were completed by hand. `--to` is required when the directory
//! holds more than one migration, so newer migrations that still need to run are never
//! marked as applied by accident. Use this when adopting an existing database. See
//! [`guide::existing_databases`][super::existing_databases] for the full workflow.
//!
//! **Example:**
//!
//! ```bash
//! scylla-rs-migrate baseline --keyspace my_app --to v20241210000000_initial_schema
//! ```
//!
//! | Flag | Default |
//! |---|---|
//! | `--path <dir>` | `src/migrations` |
//! | `--to <name>` | (required with several migrations) |
//! | `--overwrite-failed` | off |
//!
//! ## `status`: show recorded migration state
//!
//! ```bash
//! scylla-rs-migrate status --keyspace <ks> [connection flags]
//! ```
//!
//! Connects directly to the database and prints all migrations recorded in the metadata
//! table, their status, and when they were applied. Does not run any migrations.
//!
//! **Example output:**
//!
//! ```text
//! Migrations for keyspace 'my_app' (metadata: scylla_rs_migrate):
//!
//!   APPLIED     v20241120153000_create_users                        2024-11-20 15:30:01 UTC
//!   APPLIED     v20241120153100_add_email                           2024-11-20 15:31:05 UTC
//!   FAILED      v20241120153200_add_index                           2024-11-20 15:32:10 UTC
//!
//! 2 applied, 1 failed.
//! ```
//!
//! Exits with code 1 if any migrations are in `FAILED` state, so it can be used as a
//! health check in deployment pipelines.
//!
//!
//! **Note:** `status` only shows migrations already recorded in the database. To see
//! which migrations are compiled into the binary but not yet applied, call
//! `migrations::pending_migrations()` from application code (see
//! [`guide::cli`][super::cli#pending_migrations-query-without-running]).
//!
//! ## `revalidate-all`: update checksums for all applied migrations
//!
//! ```bash
//! scylla-rs-migrate revalidate-all --keyspace <ks> [connection flags] [--path <dir>]
//! ```
//!
//! Scans `--path` for migration files and calls `revalidate` on each one that is already
//! recorded in the database. Migrations not yet applied are silently skipped.
//!
//! Use this after a bulk cosmetic change to migration files (such as a repository-wide
//! `rustfmt` pass or a comment cleanup) to bring all stored checksums up to date in one
//! command instead of running `revalidate` once per file.
//!
//! | Flag | Default |
//! |---|---|
//! | `--path <dir>` | `src/migrations` |
//!
//! ## `revalidate`: update checksum after an intentional change
//!
//! ```bash
//! scylla-rs-migrate revalidate <name> --keyspace <ks> [connection flags] [--path <dir>]
//! ```
//!
//! Reads a migration source file from disk, recomputes its checksum (identical to what
//! `run_migration` does at startup), and overwrites the stored value in the database.
//!
//! Use this after a **cosmetic-only** edit to an already-applied migration: reformatting,
//! restructuring that does not change behavior, or fixing a typo in a comment. See
//! [`guide::migration_integrity`][super::migration_integrity] for guidance on when
//! revalidating is and is not appropriate.
//!
//! **Example:**
//!
//! ```bash
//! scylla-rs-migrate revalidate v20241120153000_create_users \
//!     --keyspace my_app \
//!     --uri localhost:9042
//! ```
//!
//! This command connects directly to the database (unlike `run`, it does not invoke
//! `cargo run`). The migration file is read from `--path / <name>.rs`.
//!
//! **Options:**
//!
//! | Flag | Default |
//! |---|---|
//! | `--path <dir>` | `src/migrations` |
//!
//! **Error conditions:**
//!
//! - `MigrationNotFound`: the named migration has never been applied to this keyspace.
//!   `revalidate` will not create a record for a migration that was never run.
//! - File not found: if `<path>/<name>.rs` does not exist, the command exits with code 1.
//!
//! ## `accept-schema`: keep a schema change made outside the migration system
//!
//! ```bash
//! scylla-rs-migrate accept-schema --keyspace <ks> [connection flags]
//! ```
//!
//! Records the current schema of the keyspace as the expected one, under the migration
//! lock, and prints the differences it accepted. Use this after a
//! [`SchemaMismatch`][crate::MigrationError::SchemaMismatch] caused by a change you want to
//! keep. See [`guide::safety`][super::safety].
//!
//! ## `rollback`: roll back the last N applied migrations
//!
//! ```bash
//! scylla-rs-migrate rollback --keyspace <ks> [connection flags] [--count <n>] [--bin <name>]
//! ```
//!
//! Invokes `cargo run --bin <bin> --` with `SCYLLA_ROLLBACK_COUNT=N` set in the environment,
//! which [`cli::dispatch`][crate::cli::dispatch] uses to roll back instead of migrating. See
//! [`guide::getting_started`][super::getting_started] for the binary setup.
//!
//! Migrations are rolled back in reverse order: the most recently applied migration is
//! undone first. Each rollback runs the migration's `down` function and removes its record
//! from the metadata table.
//!
//! **Example:**
//!
//! ```bash
//! scylla-rs-migrate rollback --keyspace my_app           # roll back the last 1 migration
//! scylla-rs-migrate rollback --keyspace my_app --count 3 # roll back the last 3
//! ```
//!
//! | Flag | Default |
//! |---|---|
//! | `--count <n>` | `1` |
//! | `--bin <name>` | `migrate` |
//!
//! `SCYLLA_ROLLBACK_COUNT` is **set on the subprocess** by this tool so the migration
//! binary knows how many migrations to roll back. It is not read by the CLI tool itself;
//! there is no env var shorthand for `--count`.
//!
//! ## `pending_migrations`: query without running
//!
//! The [`define_migrations!`][crate::define_migrations] macro generates a
//! `pending_migrations` function alongside `migrate_all`. It returns the tags compiled into
//! the binary that have not yet been recorded in the database, without running anything:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{MigrationError, Session, METADATA_KEYSPACE};
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! # async fn example(session: Session, keyspace: String) -> Result<(), MigrationError> {
//! let pending = migrations::pending_migrations(&session, &keyspace, METADATA_KEYSPACE).await?;
//! if pending.is_empty() {
//!     println!("Nothing to migrate.");
//! } else {
//!     println!("Pending: {:?}", pending);
//! }
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! This is useful in CI/CD pipelines for pre-deploy checks: verify what will run before
//! committing to a deployment, or block a deploy if unexpected migrations are pending.
//!
//! ## Library API (`cli` module)
//!
//! The [`scylla_rs_migrate::cli`][crate::cli] module exposes the building blocks of the CLI
//! tool as library functions, so you can call them from application code or tooling without
//! spawning a subprocess. The remaining commands map to top-level functions:
//! `revalidate` to [`revalidate_migration`][crate::revalidate_migration] and `accept-schema`
//! to [`accept_current_schema`][crate::accept_current_schema].
//!
//! ### `Config` and `connect`: connection setup
//!
//! [`Config`][crate::cli::Config] holds the connection parameters. Build one manually or
//! derive it from environment variables via its [`clap::Args`] implementation, then call
//! [`cli::connect`][crate::cli::connect] to open a session:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{MigrationError, Session, METADATA_KEYSPACE};
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! # #[cfg(feature = "cli")]
//! # async fn example(config: scylla_rs_migrate::cli::Config, session: Session) -> Result<(), MigrationError> {
//! use scylla_rs_migrate::cli::{Config, connect};
//!
//! let config = Config {
//!     uri: std::env::var("SCYLLA_URI").unwrap_or_else(|_| "localhost:9042".into()),
//!     keyspace: std::env::var("SCYLLA_KEYSPACE").expect("SCYLLA_KEYSPACE required"),
//!     user: std::env::var("SCYLLA_USER").ok(),
//!     password: std::env::var("SCYLLA_PASSWORD").ok(),
//!     lock_timeout_secs: 300,
//!     metadata_keyspace: scylla_rs_migrate::METADATA_KEYSPACE.to_owned(),
//!     metadata_consistency: scylla_rs_migrate::MetadataConsistency::Quorum,
//! };
//! let session = connect(&config).await?;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! ### `cli::dispatch`: entry point for a migration binary
//!
//! Picks `run`, `run_partial` or `rollback` based on the environment variables the CLI tool
//! sets. This is what a binary driven by `scylla-rs-migrate run` / `rollback` should call:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{MigrationError, Session, METADATA_KEYSPACE};
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! # #[cfg(feature = "cli")]
//! # async fn example(config: scylla_rs_migrate::cli::Config, session: Session) -> Result<(), MigrationError> {
//! scylla_rs_migrate::cli::dispatch(
//!     config,
//!     migrations::migrate_all,
//!     migrations::migrate_up,
//!     migrations::migrate_down,
//! ).await?;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! ### `cli::run`: apply all pending migrations
//!
//! Acquires the distributed lock, runs `migrate_all`, updates the schema hash, and releases
//! the lock. Pass the generated `migrate_all` function from your migrations module:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{MigrationError, Session, METADATA_KEYSPACE};
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! # #[cfg(feature = "cli")]
//! # async fn example(config: scylla_rs_migrate::cli::Config, session: Session) -> Result<(), MigrationError> {
//! scylla_rs_migrate::cli::run(config, migrations::migrate_all).await?;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! ### `cli::run_partial`: apply the next N pending migrations
//!
//! Same as `run` but stops after at most `count` migrations. Pass the generated `migrate_up`:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{MigrationError, Session, METADATA_KEYSPACE};
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! # #[cfg(feature = "cli")]
//! # async fn example(config: scylla_rs_migrate::cli::Config, session: Session) -> Result<(), MigrationError> {
//! scylla_rs_migrate::cli::run_partial(config, 1, migrations::migrate_up).await?;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! ### `cli::rollback`: roll back the last N applied migrations
//!
//! Acquires the lock, calls `migrate_down` in reverse order, updates the schema hash, and
//! releases the lock. Pass the generated `migrate_down`:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{MigrationError, Session, METADATA_KEYSPACE};
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! # #[cfg(feature = "cli")]
//! # async fn example(config: scylla_rs_migrate::cli::Config, session: Session) -> Result<(), MigrationError> {
//! scylla_rs_migrate::cli::rollback(config, 1, migrations::migrate_down).await?;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! [`cli::run_partial`][crate::cli::run_partial] and [`cli::rollback`][crate::cli::rollback]
//! acquire the same distributed lock as [`cli::run`][crate::cli::run], so they are safe to
//! call concurrently with other migration processes.
//!
//! The [`define_migrations!`][crate::define_migrations] macro generates the `migrate_all`,
//! `migrate_up`, and `migrate_down` functions used above. See
//! [`guide::define_migrations`][super::define_migrations] for details.
//!
//! ### `cli::status`: query recorded migration state
//!
//! Returns all migrations recorded for a keyspace, sorted by name, with applied and failed
//! counts. Does not require `Config`; pass a session directly:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{MigrationError, Session, METADATA_KEYSPACE};
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! # #[cfg(feature = "cli")]
//! # async fn example(config: scylla_rs_migrate::cli::Config, session: Session) -> Result<(), MigrationError> {
//! let report = scylla_rs_migrate::cli::status(&session, "my_keyspace", METADATA_KEYSPACE).await?;
//! println!("{} applied, {} failed", report.applied_count, report.failed_count);
//! for row in &report.records {
//!     println!("  {}  {}", row.status, row.name);
//! }
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! ### `cli::baseline`: record migrations as applied without running `up`
//!
//! Takes a slice of `(tag, source)` pairs. Already-applied migrations are skipped, and a
//! migration recorded as `FAILED` returns `PreviouslyFailedMigration`:
//!
//! ```rust,ignore
//! let migrations = &[
//!     ("v20241120153000_create_users", include_str!("migrations/v20241120153000_create_users.rs")),
//!     ("v20241120153100_add_email",    include_str!("migrations/v20241120153100_add_email.rs")),
//! ];
//! let report = scylla_rs_migrate::cli::baseline(&session, "my_keyspace", METADATA_KEYSPACE, migrations).await?;
//! println!("{} baselined, {} skipped", report.baselined, report.skipped);
//! ```
//!
//! ### `cli::revalidate_all`: update checksums for all applied migrations
//!
//! Takes a slice of `(tag, source)` pairs. Migrations not yet applied are silently skipped:
//!
//! ```rust,ignore
//! let migrations = &[
//!     ("v20241120153000_create_users", include_str!("migrations/v20241120153000_create_users.rs")),
//! ];
//! let report = scylla_rs_migrate::cli::revalidate_all(&session, "my_keyspace", METADATA_KEYSPACE, migrations).await?;
//! println!("{} revalidated, {} skipped", report.revalidated, report.skipped);
//! ```
//!
//! For single-migration revalidation use [`revalidate_migration`][crate::revalidate_migration]
//! directly (it is a top-level library function, not part of the `cli` module).
