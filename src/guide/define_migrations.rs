//! # The `define_migrations!` macro
//!
//! [`define_migrations!`][crate::define_migrations] is a proc macro placed in
//! `migrations/mod.rs`. It generates a `mod <name>;` declaration for every migration
//! and these public async functions:
//!
//! | Generated function | What it does |
//! |---|---|
//! | `migrate_all(session, ks, metadata_ks)` | Run all pending migrations in order |
//! | `migrate_up(session, ks, metadata_ks, n)` | Run at most N pending migrations |
//! | `migrate_down(session, ks, metadata_ks, n)` | Roll back the last N applied migrations in reverse order |
//! | `pending_migrations(session, ks, metadata_ks)` | Return pending tags without running anything |
//!
//! The macro supports two modes.
//!
//! ## Explicit list mode (recommended)
//!
//! ```rust,ignore
//! scylla_rs_migrate::define_migrations![
//!     v20241120153000_create_users,
//!     v20241120153100_add_email,
//!     v20241120153200_add_phone,
//! ];
//! ```
//!
//! You list each migration by its module name. Migrations run in name order, so the list
//! must be sorted: an out-of-order or duplicate entry is a compile error. The
//! `scylla-rs-migrate add` CLI command inserts new entries in sorted order automatically;
//! you rarely need to edit this file by hand.
//!
//! **Why this mode is preferred:** adding a migration modifies `mod.rs`, which Cargo treats
//! as a source change, so it recompiles the crate and the macro runs again. Discovery mode
//! does not have this property;
//! see [`guide::incremental_builds`][super::incremental_builds].
//!
//! ## Discovery mode
//!
//! ```rust,ignore
//! scylla_rs_migrate::define_migrations!("src/migrations");
//! ```
//!
//! The macro scans the given directory at compile time (relative to `CARGO_MANIFEST_DIR`)
//! and discovers all `.rs` files, excluding `mod.rs`, `lib.rs`, and `main.rs`. Migrations
//! run in the order of their module names (see the naming rules below). The generated
//! module and `include_str!` paths point at that directory, so the macro can be invoked
//! from any file.
//!
//! No registration step is needed: drop a file in the directory, and it will be included
//! the next time the crate is compiled. Cargo does not recompile the crate just because a
//! file was added to the directory, so an extra step is needed; see
//! [`guide::incremental_builds`][super::incremental_builds].
//!
//! The macro reports a compile error if the directory cannot be read, if a file name does
//! not map to a valid module name, or if two files map to the same module name (for example
//! `add-email.rs` and `add_email.rs`).
//!
//! ## What the macro generates
//!
//! `migrate_all` and `migrate_up` first check that every migration recorded in the database
//! is still compiled in (returning [`MissingMigration`][crate::MigrationError::MissingMigration]
//! otherwise), then pass the migrations in order to [`run_migration`][crate::run_migration],
//! which runs pending ones and stops on a `FAILED` record or a changed checksum.
//! `migrate_up` stops after `n` pending migrations have run.
//! `migrate_down` rolls migrations back with [`rollback_migration`][crate::rollback_migration].
//! Each migration's source is embedded with `include_str!`, so its checksum can be stored
//! on first apply and verified on later runs. See [`guide::migration_integrity`][super::migration_integrity].
//!
//! ## File naming and identifier rules
//!
//! Migration file names are transformed into Rust identifiers by the following rules,
//! applied to the file stem (name without `.rs`):
//!
//! - Hyphens (`-`) are replaced with underscores (`_`).
//! - If the name starts with a digit, an underscore is prepended.
//!
//! For example, `20241120-create-users.rs` becomes the module name `_20241120_create_users`.
//! Note that the stored migration **tag** in the database is the transformed identifier, not
//! the original filename.
//!
//! **Recommendation:** use the `v{YYYYMMDDHHMMSS}_{description}` convention. The `v` prefix
//! prevents the underscore prepend, keeps names valid identifiers without transformation,
//! and sorts correctly against any other `v`-prefixed names.
//!
//! ## Using `define_migrations!` inside a binary
//!
//! The macro can be called from anywhere a module declaration is valid, including inside
//! a `mod` block in a binary:
//!
//! ```rust,ignore
//! mod migrations {
//!     scylla_rs_migrate::define_migrations![v20241120153000_create_users];
//! }
//! ```
//!
//! In explicit list mode, module files and `include_str!` paths are resolved relative to the
//! file containing the invocation (the standard Rust rules for `mod` and `include_str!`),
//! so this only works if the migration files are where Rust expects that module's children.
//! Discovery mode (`define_migrations!("src/migrations")`) has no such constraint.
