//! # Discovery mode and rebuilds
//!
//! This page describes a build behavior that only affects **discovery mode**. If you
//! use explicit list mode (the default recommendation) you can skip this page.
//!
//! ## The problem
//!
//! Cargo decides whether to recompile a crate by checking the files it read the last time
//! it compiled it. In discovery mode, `mod.rs` contains only:
//!
//! ```rust,ignore
//! scylla_rs_migrate::define_migrations!("src/migrations");
//! ```
//!
//! The macro reads the directory itself, so Cargo does not know about it. Adding a new `.rs`
//! file to the directory changes none of the files Cargo checks, so Cargo considers the
//! crate up to date, the macro does not run again, and the new migration is silently absent
//! from the binary. The migration run succeeds without error; the new migration simply does
//! not exist as far as the binary is concerned.
//!
//! **This does not affect clean builds.** `cargo clean`, a fresh checkout and a CI build
//! without a cached target directory always pick up the full list. A build that recompiles
//! the crate for another reason, such as an edit to one of its source files, does too.
//! Setting `CARGO_INCREMENTAL=0` does not help: it changes how the crate is compiled, not
//! whether Cargo recompiles it.
//!
//! ## Why explicit list mode avoids the problem
//!
//! In explicit list mode, adding a migration means adding its name to `mod.rs`:
//!
//! ```rust,ignore
//! scylla_rs_migrate::define_migrations![
//!     v20241120153000_create_users,
//!     v20241120153100_add_email,
//!     v20241120153200_add_phone,  // ← new line
//! ];
//! ```
//!
//! Editing `mod.rs` makes Cargo recompile the crate, so the macro runs again with the full
//! list. No `build.rs` or `touch` required.
//!
//! The `scylla-rs-migrate add` command inserts new entries in sorted order automatically,
//! so you do not need to edit `mod.rs` by hand.
//!
//! ## Workarounds (if you prefer discovery mode)
//!
//! **1. `build.rs` (most automatic)**
//!
//! Add a `build.rs` at your crate root. Cargo then recompiles the crate whenever anything in
//! the directory changes:
//!
//! ```rust,no_run
//! // build.rs
//! fn main() {
//!     println!("cargo:rerun-if-changed=src/migrations");
//! }
//! ```
//!
//! Adjust the path to match the string passed to `define_migrations!`. This is a one-time
//! setup and from then on new migration files are automatically picked up.
//!
//! **2. `touch src/migrations/mod.rs`**
//!
//! Touch the file containing the `define_migrations!` invocation (or any other source file
//! of the crate) before building. Cargo sees the changed modification time and recompiles
//! the crate. No setup needed, but easy to forget.
//!
//! **3. `cargo clean`**
//!
//! A full clean build always works. Too slow for routine development.
//!
//! ## Why the library cannot fix this automatically
//!
//! The proper fix from inside the proc macro is `proc_macro::tracked_path::path`, which
//! registers a file or directory as a build dependency. Cargo would then recompile the
//! crate automatically when the directory changes. This API is behind the
//! `track_path` nightly feature gate and is unavailable on stable Rust.
//! Until it stabilises, one of the workarounds above is necessary for discovery mode.

// The `build.rs` example needs its `fn main`.
#![allow(clippy::needless_doctest_main)]
