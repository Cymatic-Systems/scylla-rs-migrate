# scylla-rs-migrate

Schema migration library and CLI for ScyllaDB and Apache Cassandra using **Rust migration scripts**.

Rust migrations give you the full language: data backfills, conditional logic, multi-step transformations, and anything else a Rust async function can do. Migration metadata is stored in a dedicated `scylla_rs_migrate` keyspace so it never pollutes your application keyspace. Schema changes are protected by a distributed CAS lock and verified with a SHA-256 schema hash after every run.

## Installation

```toml
[dependencies]
scylla-rs-migrate = "0.1"
```

## Quick start

### 1. Write a migration

Each migration is a `.rs` file with `up` and `down` async functions. The filename prefix determines execution order (alphabetical / timestamp).

```rust
// src/migrations/20241120153045_create_users.rs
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

### 2. Register the migrations folder

One macro call in `mod.rs` discovers every `.rs` file in the folder at **compile time** and generates the `migrate_all` function automatically. No manual registration needed.

```rust
// src/migrations/mod.rs
scylla_rs_migrate::define_migrations!("src/migrations");
```

Adding a new migration is as simple as dropping a new `.rs` file into the folder.

### 3. Run at startup

Call `migrate` once at startup, before your app begins serving requests.

```rust
use scylla::client::session_builder::SessionBuilder;
use scylla_rs_migrate::{migrate, Session};

async fn start() -> anyhow::Result<()> {
    let inner = SessionBuilder::new().known_node("localhost:9042").build().await?;
    let session = Session::new(inner);

    migrate(&session, "my_keyspace", 300, crate::migrations::migrate_all).await?;

    // session is ready to use
    Ok(())
}
```

`migrate` handles everything: metadata table setup, distributed lock acquisition, schema consistency check, running pending migrations in order, rollback on failure, and lock release.

## CLI

Install globally:

```bash
cargo install scylla-rs-migrate --features cli
```

### Scaffold a new migration file

```bash
scylla-rs-migrate add create_users
# → src/migrations/20241120153045_create_users.rs
```

Custom output directory:

```bash
scylla-rs-migrate add create_users --path db/migrations
```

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
    migrate,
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
    };

    let session = connect(&config).await.expect("connection failed");
    migrate(&session, &config.keyspace, config.lock_timeout_secs, migrations::migrate_all)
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

- **Metadata keyspace**: `migrations` and `migrations_metadata` tables live in the `scylla_rs_migrate` keyspace, separate from your application data.
- **Schema hash**: Before each run, the current schema is serialised to a deterministic JSON representation (all tables, views, and UDTs, sorted) and hashed with SHA-256. The hash is compared against the value stored after the last run. A mismatch means the schema was changed outside of migrations and the run is aborted.
- **Distributed lock**: A CAS lock with TTL prevents multiple application instances from running migrations concurrently. If the lock holder crashes, the TTL ensures the lock eventually expires and another instance can proceed.
- **Automatic rollback**: When a migration's `up` fails, `down` is called automatically before the error is returned.
- **Idempotent runner**: `run_migration` checks whether a migration tag has already been recorded before executing, so re-running `migrate_all` is always safe.
- **Compile-time discovery**: `define_migrations!` scans the given directory at compile time. No runtime reflection, no configuration file. Just drop a `.rs` file in the folder and it is picked up on the next build.
