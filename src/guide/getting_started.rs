//! # Getting started
//!
//! This guide walks through the full setup: writing a migration, registering it, running
//! it at application startup, and optionally setting up a standalone migration binary.
//!
//! ## 1. Add the dependency
//!
//! ```toml
//! [dependencies]
//! scylla-rs-migrate = "0.2"
//! ```
//!
//! ## 2. Write a migration
//!
//! Each migration is a `.rs` file with two async functions: `up` applies the change and
//! `down` reverses it.
//!
//! ```rust,no_run
//! // src/migrations/v20241120153000_create_users.rs
//! use scylla_rs_migrate::{execute_statements, MigrationError, Session};
//!
//! pub async fn up(session: &Session) -> Result<(), MigrationError> {
//!     execute_statements(
//!         session,
//!         "CREATE TABLE users (
//!             id    uuid,
//!             email text,
//!             PRIMARY KEY (id)
//!         )",
//!     )
//!     .await
//! }
//!
//! pub async fn down(session: &Session) -> Result<(), MigrationError> {
//!     execute_statements(session, "DROP TABLE users").await
//! }
//! ```
//!
//! [`execute_statements`][crate::execute_statements] splits the string on `;` and runs
//! each statement in order. For more complex migrations (data backfills, conditional
//! logic, multi-step transforms) use the full Rust async context:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{MigrationError, Session};
//! pub async fn up(session: &Session) -> Result<(), MigrationError> {
//!     session
//!         .query_unpaged("ALTER TABLE users ADD verified boolean", &[])
//!         .await?;
//!
//!     let rows = session
//!         .query_unpaged("SELECT id FROM users", &[])
//!         .await?
//!         .into_rows_result()?;
//!
//!     for row in rows.rows::<(uuid::Uuid,)>()? {
//!         let (id,) = row?;
//!         session
//!             .query_unpaged("UPDATE users SET verified = true WHERE id = ?", (id,))
//!             .await?;
//!     }
//!     Ok(())
//! }
//! ```
//!
//! ### Naming convention
//!
//! Files should be named `v{YYYYMMDDHHMMSS}_{description}.rs`, with the timestamp in UTC.
//! The `v` prefix makes the name a valid Rust identifier without transformation. The
//! timestamp ensures alphabetical order matches chronological order. The `scylla-rs-migrate add` command generates names
//! in this format automatically.
//!
//! ## 3. Register migrations
//!
//! Create `src/migrations/mod.rs` and list each migration by module name:
//!
//! ```rust,ignore
//! // src/migrations/mod.rs
//! scylla_rs_migrate::define_migrations![
//!     v20241120153000_create_users,
//!     v20241120153100_add_email,
//! ];
//! ```
//!
//! This macro generates `mod` declarations for each entry and several `pub async fn` helpers:
//!
//! | Generated function | What it does |
//! |---|---|
//! | `migrate_all(session, ks, metadata_ks)` | Run all pending migrations |
//! | `migrate_up(session, ks, metadata_ks, n)` | Run at most N pending migrations |
//! | `migrate_down(session, ks, metadata_ks, n)` | Roll back the last N applied migrations |
//! | `pending_migrations(session, ks, metadata_ks)` | List pending tags without running |
//!
//! See [`guide::define_migrations`][super::define_migrations] for details on explicit list
//! vs discovery mode.
//!
//! ## 4. Run at application startup
//!
//! Call [`migrate`][crate::migrate] once before your application begins serving requests:
//!
//! ```rust,no_run
//! use scylla::client::session_builder::SessionBuilder;
//! use scylla_rs_migrate::{migrate, Session};
//!
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! // `mod migrations;` (src/migrations/mod.rs from step 3) is declared in main.rs
//!
//! async fn start() -> Result<(), Box<dyn std::error::Error>> {
//!     let inner = SessionBuilder::new()
//!         .known_node("localhost:9042")
//!         .build()
//!         .await?;
//!     let session = Session::new(inner);
//!
//!     migrate(&session, "my_keyspace", 300, scylla_rs_migrate::METADATA_KEYSPACE, migrations::migrate_all).await?;
//!
//!     // session is ready; begin serving requests
//!     Ok(())
//! }
//! # fn main() {}
//! ```
//!
//! `migrate` will:
//!
//! - run each pending migration once, in name order, while holding a distributed lock so
//!   that concurrent instances do not run migrations at the same time;
//! - refuse to run if the schema was changed outside the migration system since the last
//!   run;
//! - switch `session` to `my_keyspace`, so migrations can use unqualified table names.
//!
//! `my_keyspace` must already exist: the library never creates the application keyspace,
//! so its replication is always your choice. The `scylla_rs_migrate` metadata keyspace is
//! created on the first run if needed, with the same replication as `my_keyspace`.
//!
//! The third argument (`300`) is the lock TTL in seconds: if an instance crashes while
//! holding the lock, others can take it after this long. It must be positive; set it to a
//! value comfortably larger than your longest migration run.
//!
//! ## 5. Pre-deploy check (optional)
//!
//! The generated `migrations` module also exposes `pending_migrations`, which returns the
//! list of compiled-in migration tags not yet recorded in the database, without running
//! anything:
//!
//! ```rust,no_run
//! # use scylla_rs_migrate::{MigrationError, Session};
//! # mod migrations { scylla_rs_migrate::define_migrations!("tests/fixture_migrations"); }
//! # async fn example(session: Session) -> Result<(), MigrationError> {
//! let pending = migrations::pending_migrations(&session, "my_keyspace", scylla_rs_migrate::METADATA_KEYSPACE).await?;
//! if !pending.is_empty() {
//!     println!("Migrations to apply: {:?}", pending);
//! }
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! This is useful in CI/CD pipelines to verify what will run before committing to a
//! deployment, or to block a rollout if unexpected migrations are queued.
//!
//! ## 6. Standalone migration binary (optional)
//!
//! For CI/CD pipelines or deployments where migrations run before the application starts,
//! add a dedicated binary:
//!
//! ```toml
//! # Cargo.toml
//! [[bin]]
//! name = "migrate"
//! path = "src/bin/migrate.rs"
//!
//! [dependencies]
//! scylla-rs-migrate = { version = "0.2", features = ["cli"] }
//! tokio = { version = "1", features = ["full"] }
//! ```
//!
//! ```rust,ignore
//! // src/bin/migrate.rs
//! use clap::Parser;
//! use scylla_rs_migrate::cli::{self, Config};
//!
//! mod migrations {
//!     scylla_rs_migrate::define_migrations!("src/migrations");
//! }
//!
//! #[derive(Parser)]
//! struct Args {
//!     #[command(flatten)]
//!     config: Config,
//! }
//!
//! #[tokio::main]
//! async fn main() {
//!     let config = Args::parse().config;
//!     cli::dispatch(config, migrations::migrate_all, migrations::migrate_up, migrations::migrate_down)
//!         .await
//!         .expect("migration failed");
//! }
//! ```
//!
//! [`cli::dispatch`][crate::cli::dispatch] applies all pending migrations, the next N, or
//! rolls back the last N, depending on what the CLI tool asked for.
//!
//! Run it via the CLI tool:
//!
//! ```bash
//! scylla-rs-migrate run --keyspace my_app            # apply all pending
//! scylla-rs-migrate run --keyspace my_app --limit 1  # apply only the next 1
//! scylla-rs-migrate rollback --keyspace my_app        # roll back the last 1
//! scylla-rs-migrate rollback --keyspace my_app --count 3  # roll back the last 3
//! ```
//!
//! Or directly:
//!
//! ```bash
//! SCYLLA_KEYSPACE=my_app cargo run --bin migrate
//! SCYLLA_KEYSPACE=my_app SCYLLA_MIGRATE_LIMIT=1 cargo run --bin migrate
//! SCYLLA_KEYSPACE=my_app SCYLLA_ROLLBACK_COUNT=1 cargo run --bin migrate
//! ```
//!
//! The CLI tool sets these variables for you; `cli::dispatch` reads them.
