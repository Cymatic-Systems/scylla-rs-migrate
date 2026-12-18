# scylla-rs-migrate

A library for performing schema migrations in ScyllaDB and Apache Cassandra using **Rust migration scripts**.

This library allows you to perform complex operations during migrations using Rust code you would otherwise be unable to with just CQL scripts alone due to its several limitations in comparison to SQL: data backfills, conditional logic, multistep transformations, and anything else a Rust async function can do.

The Metadata used by this library is stored in a dedicated keyspace, so it never affects your application keyspace. Schema changes are protected by a distributed CAS lock and verified with SHA-256 schema hash after every run (note: comments and whitespace are **ignored** during migration script hash calculation).

## Installation

```toml
[dependencies]
scylla-rs-migrate = "0.1"
```

## Quick start

### 1. Writing a migration

Each migration is a `.rs` file which must include an `up` and `down` async function in it. The order of execution from multiple migrations is determined by the filename prefix.

```rust
// src/migrations/v20241120153000_create_users.rs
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

There are two ways to get all the migration scripts registered, both have their own benefits and drawbacks.

#### 2.1 Using an explicit list mode (recommended)

The CLI automatically includes new scripts on the list for you if you use it to create a new migration. 
However, if you are not using it, then you always need to manually include a new migration script in the list, and you could miss it by accident.

```rust
// src/migrations/mod.rs
scylla_rs_migrate::define_migrations![
    v20241120153000_create_users,
    v20241120153100_add_email,
];
```

#### 2.2 Using file discovery mode

Removes the need to specify the file list entirely, but due to incremental build caching from the Rust compiler some setup is needed to avoid this problem. See below.

```rust
// src/migrations/mod.rs
scylla_rs_migrate::define_migrations!("src/migrations");
```
<details>
<summary>Fixing new migration not picked up after `cargo build`</summary>

Cargo's incremental compiler caches the output of proc macro, keyed on the source text of `mod.rs`. Since that file never changes when you add a migration file, Cargo reuses the stale expansion and silently omits the new migration from the binary, which results in new migration files being ignored.

There are multiple ways to get around this problem:
- Run `touch src/migrations/mod.rs` before building each time. No setup required, but easy to forget.
- Set `CARGO_INCREMENTAL=0` before `cargo build`, this disables incremental compilation on the build.
- Run `cargo clean`, followed by a full rebuild.
- Add `build.rs` at your crate root for automatic invalidation on any directory change:

```rust
// build.rs
fn main() {
    println!("cargo:rerun-if-changed=src/migrations");
}
```

</details>

### 3. Run at startup

Call `migrate` once at startup.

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

The `migrate` function call handles everything: metadata table setup, distributed lock acquisition, schema consistency check, running pending migrations in order, rollback on failure, and lock release.

By default, this library uses the keyspace "scylla_rs_migrate" for storing the metadata used by migrations. You can customize it by changing the argument `METADATA_KEYSPACE` from the example above, this is useful to isolate the metadata for a given project on a shared cluster. See the safety docs for caveats.
Note: The namespace `my_keyspace` in the example above is **not** created by the library, it must exist before calling `migrate`. Only the metadata keyspace is created automatically, it uses the same replication as your keyspace.

## CLI

Install globally:

```bash
cargo install scylla-rs-migrate --features cli
```

### Scaffold a new migration file

```bash
scylla-rs-migrate add create_users
# → src/migrations/v20241120153000_create_users.rs
```

Optionally using a custom output directory:

```bash
scylla-rs-migrate add create_users --path db/migrations
```

### Using this library with an existing database

If you are adding this library to a project with an existing schema, see the doc guide **Adopting an existing database**.

In short: you can connect to your ScyllaDB/Cassandra cluster and dump the schema with `DESCRIBE KEYSPACE`, write the output as the first migration, then run the CLI command `baseline` to mark it as applied.

```bash
scylla-rs-migrate baseline --keyspace my_app --path src/migrations
```

### Show migration status

```bash
scylla-rs-migrate status --keyspace my_app
```

This command shows all recorded migrations and their status (either `APPLIED` or `FAILED`) with the timestamp of when it was executed. The command exits with code 1 if any migrations have a `FAILED` state.

### Standalone migration binary

By adding a dedicated `migrate` binary to your project, you can invoke the library with `scylla-rs-migrate run`:

```toml
# Cargo.toml
[dependencies]
scylla-rs-migrate = { version = "0.1", features = ["cli"] }
tokio = { version = "1", features = ["full"] }
# Allows 'clap' pass along the params directly to the library
clap = { version = "4", features = ["derive"] }

[[bin]]
name = "migrate"
path = "src/bin/migrate.rs"
```

```rust
// src/bin/migrate.rs
use clap::Parser;
use scylla_rs_migrate::cli::{dispatch, Config};

// Normally this would be placed in a file, but you can leave it like this for simplicity.
mod migrations {
    scylla_rs_migrate::define_migrations!("src/migrations");
}

// This lets clap deal with the params the library supports automatically
#[derive(Parser)]
struct Args {
    #[command(flatten)]
    config: Config,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    // does "run", "partial_run" or "rollback" depending on what params were passed to the CLI
    dispatch(args.config, migrations::migrate_all, migrations::migrate_up, migrations::migrate_down)
        .await
        .expect("migration failed");
}
```

You can run it via the CLI tool:

```bash
scylla-rs-migrate run --uri localhost:9042 --keyspace my_app --user admin --password secret
scylla-rs-migrate run --keyspace my_app --limit 1        # apply single next pending migration
scylla-rs-migrate rollback --keyspace my_app --count 1   # rolls back the last applied migration
```

## Running complex migrations

For migrations that go beyond simple CQL one-liners (e.g.: creating/dropping tables), use the full Rust async context: query existing rows, transform data, run conditional logic.

```rust
use scylla::statement::batch::{Batch, BatchType};
use scylla_rs_migrate::{MigrationError, Session};

pub async fn up(session: &Session) -> Result<(), MigrationError> {
    session
        .query_unpaged("ALTER TABLE users ADD email_verified boolean", &[])
        .await?;

    // Set all users 'email_verified' to true
    let prepared = session
        .prepare("UPDATE users SET email_verified = true WHERE id = ?")
        .await?;

    let rows = session
        .query_unpaged("SELECT id FROM users", &[])
        .await?
        .into_rows_result()?;

    let ids: Vec<(uuid::Uuid,)> = rows.rows::<(uuid::Uuid,)>()?.collect::<Result<_, _>>()?;

    // ideally when making changes to lots of rows its best to use batches
    for chunk in ids.chunks(100) {
        // in this specific example unlogged batches are fine, because if it fails midway `down` get called.
        // if you're making changes like this that cannot be reversed with `down` easily, consider using logged batch.
        let mut batch = Batch::new(BatchType::Unlogged);
        chunk.iter().for_each(|_| batch.append_statement(prepared.clone()));
        session.batch(&batch, chunk).await?;
    }

    Ok(())
}

pub async fn down(session: &Session) -> Result<(), MigrationError> {
    scylla_rs_migrate::execute_statements(session, "ALTER TABLE users DROP email_verified").await
}
```

It is highly recommended that each migration file is self-contained, to avoid unpredictable side effects. For more details, see the doc guide **Best practices**.

# Contributing

Contributions are welcome. Feel free to submit a Pull Request, but please avoid submitting massive PRs (>1000 changes). For major changes, please open an issue first to discuss what you would like to change or get implemented.

# License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
