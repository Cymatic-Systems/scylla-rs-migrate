# scylla-rs-migrate

Schema migration library and CLI for ScyllaDB and Apache Cassandra using **Rust migration scripts**.

Rust migrations give you the full language: data backfills, conditional logic, multi-step transformations, and anything else a Rust async function can do. Migration metadata is stored in a dedicated keyspace so it never pollutes your application keyspace. Schema changes are protected by a distributed CAS lock and verified with a SHA-256 schema hash after every run.

## Installation

```toml
[dependencies]
scylla-rs-migrate = "0.1"
```

## Quick start

### 1. Write a migration

Each migration is a `.rs` file with `up` and `down` async functions. The filename prefix determines execution order (alphabetical / timestamp).

```rust
// src/migrations/v202411201530_create_users.rs
use scylla_rs_migrate::{execute_statements, MigrationError, Session};

pub async fn up(session: &Session) -> Result<(), MigrationError> {
    execute_statements(
        session,
        "CREATE TABLE users (id uuid, email text, PRIMARY KEY (id))",
    )
    .await
}

pub async fn down(session: &Session) -> Result<(), MigrationError> {
    execute_statements(session, "DROP TABLE users").await
}
```

### 2. Register your migrations

One macro call in `mod.rs` generates the `migrate_all` function. Two modes are available.

**Explicit list (recommended)** — you list each migration by name. The `add` command keeps this file up to date automatically:

```rust
// src/migrations/mod.rs
scylla_rs_migrate::define_migrations![
    v202411201530_create_users,
    v202411201531_add_email,
];
```

**Discovery** — scans the folder at compile time, no registration needed, but requires a one-time `build.rs` to avoid stale incremental builds (see Troubleshooting):

```rust
// src/migrations/mod.rs
scylla_rs_migrate::define_migrations!("src/migrations");
```

### 3. Run at startup

Call `migrate` once at startup, before your app begins serving requests.

```rust
use scylla::client::session_builder::SessionBuilder;
use scylla_rs_migrate::{migrate, Session, METADATA_KEYSPACE};

mod migrations;

async fn start() -> anyhow::Result<()> {
    let inner = SessionBuilder::new().known_node("localhost:9042").build().await?;
    let session = Session::new(inner);

    migrate(&session, "my_keyspace", 300, METADATA_KEYSPACE, migrations::migrate_all).await?;

    // session is ready to use
    Ok(())
}
```

`migrate` handles everything: metadata table setup, distributed lock acquisition, schema consistency check, running pending migrations in order, rollback on failure, and lock release.

The fourth argument is the metadata keyspace name. `METADATA_KEYSPACE` (`"scylla_rs_migrate"`) is the default. Pass a custom name to isolate metadata for this project on a shared cluster — see the safety docs for caveats.

## CLI

Install globally:

```bash
cargo install scylla-rs-migrate --features cli
```

### Scaffold a new migration file

```bash
scylla-rs-migrate add create_users
# → src/migrations/v202411201530_create_users.rs
```

Custom output directory:

```bash
scylla-rs-migrate add create_users --path db/migrations
```

### Adopt an existing database

If you are adding this library to a project with an existing schema, see the
[**Adopting an existing database**](https://docs.rs/scylla-rs-migrate/latest/scylla_rs_migrate/guide/existing_databases/index.html)
guide. The short version: dump the schema with `DESCRIBE KEYSPACE`, write it as the first
migration, then run `baseline` to mark it as applied without re-creating anything.

```bash
scylla-rs-migrate baseline --keyspace my_app --path src/migrations
```

### Show migration status

```bash
scylla-rs-migrate status --keyspace my_app
```

Prints all recorded migrations with their status (`APPLIED` / `FAILED`) and timestamp. Exits with code 1 if any are in a `FAILED` state.

### Standalone migration binary

Add a dedicated `migrate` binary to your project so `scylla-rs-migrate run` can invoke it:

```toml
# Cargo.toml
[dependencies]
scylla-rs-migrate = { version = "0.1", features = ["cli"] }
tokio = { version = "1", features = ["full"] }

[[bin]]
name = "migrate"
path = "src/bin/migrate.rs"
```

```rust
// src/bin/migrate.rs
use scylla_rs_migrate::{
    cli::{connect, Config},
    migrate, METADATA_KEYSPACE,
};

mod migrations {
    scylla_rs_migrate::define_migrations!("src/migrations");
}

#[tokio::main]
async fn main() {
    let config = Config {
        uri: std::env::var("SCYLLA_URI").unwrap_or_else(|_| "localhost:9042".into()),
        keyspace: std::env::var("SCYLLA_KEYSPACE").expect("SCYLLA_KEYSPACE required"),
        user: std::env::var("SCYLLA_USER").ok(),
        password: std::env::var("SCYLLA_PASSWORD").ok(),
        lock_timeout_secs: 300,
        metadata_keyspace: METADATA_KEYSPACE.to_owned(),
    };

    let session = connect(&config).await.expect("connection failed");
    migrate(&session, &config.keyspace, config.lock_timeout_secs, &config.metadata_keyspace, migrations::migrate_all)
        .await
        .expect("migration failed");
}
```

Run via the CLI tool:

```bash
scylla-rs-migrate run --uri localhost:9042 --keyspace my_app
# or with credentials
scylla-rs-migrate run --uri localhost:9042 --keyspace my_app --user admin --password secret
```

Or directly with environment variables:

```bash
SCYLLA_URI=localhost:9042 SCYLLA_KEYSPACE=my_app cargo run --bin migrate
```

## Complex migrations

For migrations that go beyond DDL, use the full Rust async context: query existing rows, transform data, run conditional logic.

```rust
use scylla_rs_migrate::{MigrationError, Session};

pub async fn up(session: &Session) -> Result<(), MigrationError> {
    session
        .query_unpaged("ALTER TABLE users ADD verified boolean", &[])
        .await?;

    // backfill: mark all existing users as verified
    let rows = session
        .query_unpaged("SELECT id FROM users", &[])
        .await?
        .into_rows_result()?;

    for row in rows.rows::<(uuid::Uuid,)>()? {
        let (id,) = row?;
        session
            .query_unpaged("UPDATE users SET verified = true WHERE id = ?", (id,))
            .await?;
    }

    Ok(())
}

pub async fn down(session: &Session) -> Result<(), MigrationError> {
    scylla_rs_migrate::execute_statements(session, "ALTER TABLE users DROP verified").await
}
```

## How it works

- **Metadata keyspace**: three tables (`migrations`, `migrations_metadata`, and `library_version`) live in a dedicated keyspace (default: `scylla_rs_migrate`), separate from your application data. The name is configurable per `migrate` call.
- **Schema hash**: before each run, the current keyspace schema is serialized to a deterministic JSON representation and hashed with SHA-256. The hash is compared against the value stored after the last run. A mismatch means the schema was changed outside of migrations and the run is aborted.
- **Distributed lock**: a CAS lock with TTL prevents multiple application instances from running migrations concurrently. The lock records the holder's hostname and PID. If the lock holder crashes, the TTL ensures the lock eventually expires and another instance can proceed.
- **Automatic rollback**: when a migration's `up` fails, `down` is called automatically before the error is returned. If `down` also fails, the migration is recorded as `FAILED` and subsequent runs abort immediately with a clear error.
- **Integrity checks**: each migration's source file is hashed at compile time (via the Rust token stream, so formatting and comments are ignored). The hash is stored on first apply and verified on every subsequent run.
- **Idempotent runner**: `run_migration` checks whether a migration tag has already been recorded before executing, so re-running `migrate_all` is always safe.
- **Compile-time macro**: `define_migrations!` generates `mod` declarations, `migrate_all`, and `pending_migrations` at compile time.

## Troubleshooting

### New migration not picked up after `cargo build` (discovery mode, local development only)

This does not affect explicit list mode. In discovery mode, Cargo's incremental compiler caches proc macro output keyed on the source text of `mod.rs`. That file never changes when you add a migration file, so Cargo can reuse the stale expansion and silently omit the new migration from the binary. CI and any clean build are unaffected.

**Options, from lightest to most automatic:**

- `touch src/migrations/mod.rs` before building. No setup required, but easy to forget.
- `CARGO_INCREMENTAL=0 cargo build` to disable incremental compilation for that build.
- `cargo clean` followed by a full rebuild.
- Add a `build.rs` at your crate root for automatic invalidation on any directory change:

```rust
// build.rs
fn main() {
    println!("cargo:rerun-if-changed=src/migrations");
}
```

Adjust the path to match the argument passed to `define_migrations!`.
