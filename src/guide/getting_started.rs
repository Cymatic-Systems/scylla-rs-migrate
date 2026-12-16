//! # Getting started
//!
//! This guide walks through the full setup: writing a migration, registering it, running
//! it at application startup, and optionally setting up a standalone migration binary.
//!
//! ## 1. Add the dependency
//!
//! ```toml
//! [dependencies]
//! scylla-rs-migrate = "0.1"
//! ```
//!
//! ## 2. Write a migration
//!
//! Each migration is a `.rs` file with two async functions: `up` applies the change and
//! `down` reverses it.
//!
//! ```rust,ignore
//! // src/migrations/v202411201530_create_users.rs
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
//! each statement in order. For more complex migrations — data backfills, conditional
//! logic, multi-step transforms — use the full Rust async context:
//!
//! ```rust,ignore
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
//! Files should be named `v{YYYYMMDDHHMM}_{description}.rs`. The `v` prefix makes the
//! name a valid Rust identifier without transformation. The timestamp ensures alphabetical
//! order matches chronological order. The `scylla-rs-migrate add` command generates names
//! in this format automatically.
//!
//! ## 3. Register migrations
//!
//! Create `src/migrations/mod.rs` and list each migration by module name:
//!
//! ```rust,ignore
//! // src/migrations/mod.rs
//! scylla_rs_migrate::define_migrations![
//!     v202411201530_create_users,
//!     v202411201531_add_email,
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
//! ```rust,ignore
//! use scylla::client::session_builder::SessionBuilder;
//! use scylla_rs_migrate::{migrate, Session};
//!
//! mod migrations;
//!
//! async fn start() -> anyhow::Result<()> {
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
//! ```
//!
//! `migrate` will:
//!
//! 1. Create the `my_keyspace` keyspace and the `scylla_rs_migrate` metadata keyspace if
//!    they do not exist.
//! 2. Acquire a distributed CAS lock to prevent concurrent runs.
//! 3. Verify the live schema matches the hash stored after the last run.
//! 4. Call `migrate_all`, which runs each pending migration in order.
//! 5. Update the stored schema hash.
//! 6. Release the lock.
//!
//! The third argument (`300`) is the lock TTL in seconds. Set it to a value comfortably
//! larger than your longest migration.
//!
//! ## 5. Pre-deploy check (optional)
//!
//! The generated `migrations` module also exposes `pending_migrations`, which returns the
//! list of compiled-in migration tags not yet recorded in the database — without running
//! anything:
//!
//! ```rust,ignore
//! let pending = migrations::pending_migrations(&session, "my_keyspace", scylla_rs_migrate::METADATA_KEYSPACE).await?;
//! if !pending.is_empty() {
//!     println!("Migrations to apply: {:?}", pending);
//! }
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
//! scylla-rs-migrate = { version = "0.1", features = ["cli"] }
//! tokio = { version = "1", features = ["full"] }
//! ```
//!
//! ```rust,ignore
//! // src/bin/migrate.rs
//! use scylla_rs_migrate::cli::{self, Config};
//!
//! mod migrations {
//!     scylla_rs_migrate::define_migrations![
//!         v202411201530_create_users,
//!         v202411201531_add_email,
//!     ];
//! }
//!
//! #[tokio::main]
//! async fn main() {
//!     let config = Config {
//!         uri: std::env::var("SCYLLA_URI").unwrap_or_else(|_| "localhost:9042".into()),
//!         keyspace: std::env::var("SCYLLA_KEYSPACE").expect("SCYLLA_KEYSPACE required"),
//!         user: std::env::var("SCYLLA_USER").ok(),
//!         password: std::env::var("SCYLLA_PASSWORD").ok(),
//!         lock_timeout_secs: 300,
//!         metadata_keyspace: scylla_rs_migrate::METADATA_KEYSPACE.to_owned(),
//!     };
//!
//!     if let Ok(raw) = std::env::var("SCYLLA_ROLLBACK_COUNT") {
//!         let count: usize = raw.parse().expect("SCYLLA_ROLLBACK_COUNT must be a number");
//!         cli::rollback(config, count, migrations::migrate_down)
//!             .await
//!             .expect("rollback failed");
//!     } else if let Ok(raw) = std::env::var("SCYLLA_MIGRATE_LIMIT") {
//!         let limit: usize = raw.parse().expect("SCYLLA_MIGRATE_LIMIT must be a number");
//!         cli::run_partial(config, limit, migrations::migrate_up)
//!             .await
//!             .expect("partial migrate failed");
//!     } else {
//!         cli::run(config, migrations::migrate_all)
//!             .await
//!             .expect("migration failed");
//!     }
//! }
//! ```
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
//! The env vars are forwarded automatically by the CLI tool when set.
