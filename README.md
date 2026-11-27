# scylla-rs-migrate

Schema migration library and CLI for ScyllaDB and Apache Cassandra using **Rust migration scripts**.

Rust migrations give you the full language: data backfills, conditional logic, multi-step transformations, and anything else a normal database query can do.

Migration metadata is stored in a dedicated `scylla_rs_migrate` keyspace so it never pollutes your application keyspace. Schema changes are protected by a distributed CAS lock and verified with a SHA-256 schema hash after every run.

## Installation

```toml
# Cargo.toml
[dependencies]
scylla-rs-migrate = { version = "0.1", features = ["cli"] }
eachmodule = "0.1"  # for auto-discovery of migration files
```

Install the CLI globally:

```bash
cargo install scylla-rs-migrate --features cli
```

## CLI

### Add a migration

```bash
scylla-rs-migrate add create_users
# → creates src/migrations/20241120153045_create_users.rs
```

Custom output path:

```bash
scylla-rs-migrate add create_users --path db/migrations
```

### Run migrations

The `run` command delegates to a `migrate` binary in your project (see [Library usage](#library-usage)):

```bash
scylla-rs-migrate run --uri localhost:9042 --keyspace my_app
scylla-rs-migrate run --uri localhost:9042 --keyspace my_app --user admin --password secret
```

Alternatively, set environment variables and run directly:

```bash
SCYLLA_URI=localhost:9042 SCYLLA_KEYSPACE=my_app cargo run --bin migrate
```

## Library usage

### 1. Write migration files

Each migration is a plain `.rs` file with `up` and `down` async functions. The filename prefix determines order (alphabetical/timestamp).

```rust
// src/migrations/20241120153045_create_users.rs
use scylla_rs_migrate::{MigrationError, Session, execute_statements};

pub async fn up(session: &Session) -> Result<(), MigrationError> {
    execute_statements(session, "
        CREATE TABLE users (
            id   uuid,
            email text,
            PRIMARY KEY (id)
        )
    ").await
}

pub async fn down(session: &Session) -> Result<(), MigrationError> {
    execute_statements(session, "DROP TABLE users").await
}
```

### 2. Create a migrations module

`eachmodule::template!` discovers every `.rs` file in the given directory at **compile time** and wires them up automatically — no manual registration needed.

```rust
// src/migrations/mod.rs
use scylla_rs_migrate::{metadata, run_migration, MigrationError, Session};

eachmodule::template!("src/migrations", "mod {};");

pub async fn migrate_all(session: &Session, keyspace: &str) -> Result<(), MigrationError> {
    let done = metadata::common::get_executed_migrations(session, keyspace).await?;

    eachmodule::template!(
        "src/migrations",
        "if !done.contains(\"{}\") {
            run_migration(session, keyspace, \"{}\", {}::up, {}::down).await?;
        }"
    );
    Ok(())
}
```

### 3a. Integrate into your application

Call `migrate` once at startup, before your app starts serving requests.

```rust
use scylla_rs_migrate::{Session, migrate};
use scylla::SessionBuilder;

async fn start() -> anyhow::Result<()> {
    let inner = SessionBuilder::new().known_node("localhost:9042").build().await?;
    let session = Session::new(inner);

    migrate(&session, "my_app", 300, app::migrations::migrate_all).await?;

    // session is now ready to use
    Ok(())
}
```

### 3b. Standalone migration binary (enables `scylla-rs-migrate run`)

Add a `migrate` binary to your project:

```rust
// src/bin/migrate.rs
use scylla_rs_migrate::cli::{Config, run};

#[tokio::main]
async fn main() {
    let config = Config {
        uri: std::env::var("SCYLLA_URI").unwrap_or("localhost:9042".into()),
        keyspace: std::env::var("SCYLLA_KEYSPACE").expect("SCYLLA_KEYSPACE required"),
        user: std::env::var("SCYLLA_USER").ok(),
        password: std::env::var("SCYLLA_PASSWORD").ok(),
        lock_timeout_secs: 300,
    };

    run(config, app::migrations::migrate_all).await.unwrap();
}
```

## How it works

- Migration metadata (`migrations`, `migrations_metadata`) lives in the `scylla_rs_migrate` keyspace, separate from your data.
- Before each run the current schema is hashed (SHA-256 over a deterministic JSON representation of all tables, views, and UDTs). The hash is compared against the value stored after the last run; a mismatch means the schema was changed outside of migrations and the run is aborted.
- A CAS lock with TTL prevents multiple application instances from running migrations concurrently. If the lock holder crashes, the TTL ensures the lock eventually expires.
- When a migration's `up` fails, `down` is called automatically before the error is returned.
