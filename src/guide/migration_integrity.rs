//! # Migration integrity (checksums)
//!
//! The source of every migration file is embedded in the binary at compile time and hashed
//! when migrations run. The hash is stored in the metadata table the first time the
//! migration runs and verified on every subsequent run.
//! Editing an already-applied migration file causes
//! [`MigrationError::ChecksumMismatch`][crate::MigrationError::ChecksumMismatch], which
//! aborts the entire migration run before any `up` function executes.
//!
//! ## What is hashed
//!
//! The hash is computed over the **Rust token stream** of the source file, not raw bytes.
//! The source is parsed into tokens (via `proc_macro2`), which drops comments (including
//! doc comments) and whitespace, and a canonical rendering of the tokens is hashed with
//! SHA-256.
//!
//! | Change to the migration file | Affects checksum? |
//! |---|---|
//! | Different CQL in a string literal | **Yes** |
//! | Different logic, control flow, or conditions | **Yes** |
//! | Renamed identifier or variable | **Yes** |
//! | Added or changed import | **Yes** |
//! | Added, edited, or removed comment or doc comment | No |
//! | Reformatted by `rustfmt` | No |
//! | Different whitespace or blank lines | No |
//!
//! If the source cannot be parsed as valid Rust tokens, the hash falls back to raw bytes.
//! An unparseable file and a parseable file with identical semantics will produce
//! different hashes.
//!
//! **Comment changes are invisible to the checksum.** Adding, editing, or removing a
//! comment in an already-applied migration file will not trigger `ChecksumMismatch` on the
//! next run. If you want to annotate a migration in a way that is visible to the integrity
//! check, use a string constant or a no-op expression in the source instead of a comment.
//!
//! ## When you get `ChecksumMismatch`
//!
//! First, identify whether the change was intentional.
//!
//! ### The change was unintentional
//!
//! Revert the migration file to its state at last apply and re-deploy. Common causes of
//! unintentional changes:
//!
//! - A merge conflict left different code in the migration.
//! - A bulk refactoring tool touched files it should not have.
//! - The wrong branch was deployed.
//!
//! ### The change is cosmetic (reformatting, restructured but identical behavior)
//!
//! Confirm the before and after are semantically equivalent, then update the stored
//! checksum with the CLI:
//!
//! ```bash
//! scylla-rs-migrate revalidate v20241120153000_create_users \
//!     --keyspace my_app \
//!     --uri localhost:9042
//! ```
//!
//! This reads `src/migrations/v20241120153000_create_users.rs` from disk, normalizes it
//! identically to how `run_migration` does, and overwrites the stored value. The command
//! refuses to operate on a migration that has never been applied. Use `--path` if your
//! migrations are not in `src/migrations`.
//!
//! ### The change is semantic (the migration now does something different)
//!
//! **Do not revalidate.** The migration has already run against your database; changing
//! what it does creates a permanent divergence between the recorded history and the actual
//! state. The correct response is to write a new migration that corrects or extends the
//! previous one and leave the original file unchanged.
//!
//! ## How the hash reaches the database
//!
//! The [`define_migrations!`][crate::define_migrations] macro generates a call to
//! [`run_migration`][crate::run_migration] for each migration, passing
//! `include_str!("v20241120153000_create_users.rs")` as the source argument. The source is
//! embedded into the binary at compile time. At runtime, `run_migration` normalizes and
//! hashes it. This means:
//!
//! - Changing a migration file and recompiling produces a binary with a new hash.
//! - The hash in the binary is compared against the hash stored in the database.
//! - If they differ, the run is aborted.
