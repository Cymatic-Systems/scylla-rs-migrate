//! # Discovery mode and incremental builds
//!
//! This page describes a caching behavior that only affects **discovery mode**. If you
//! use explicit list mode (the default recommendation) you can skip this page.
//!
//! ## The problem
//!
//! Cargo's incremental compiler caches proc macro output keyed on the **source text of the
//! file containing the macro invocation**. In discovery mode, `mod.rs` contains only:
//!
//! ```rust,ignore
//! scylla_rs_migrate::define_migrations!("src/migrations");
//! ```
//!
//! That text never changes when you add a new `.rs` file to the directory. Cargo reuses the
//! stale cached expansion and the new migration is silently absent from the binary. The
//! migration run succeeds without error; the new migration simply does not exist as far as
//! the binary is concerned.
//!
//! **This does not affect CI or clean builds.** `cargo clean`, any build on a fresh
//! checkout, and builds with `CARGO_INCREMENTAL=0` will always pick up the full list.
//! The problem only appears in local development with incremental compilation active.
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
//! Editing `mod.rs` changes its source text, which Cargo always treats as a cache miss.
//! The macro re-expands with the full list. No `build.rs` or `touch` required.
//!
//! The `scylla-rs-migrate add` command inserts new entries in sorted order automatically,
//! so you do not need to edit `mod.rs` by hand.
//!
//! ## Workarounds (if you prefer discovery mode)
//!
//! **1. `build.rs` (most automatic)**
//!
//! Add a `build.rs` at your crate root. Cargo will trigger a full rebuild whenever the
//! directory contents change:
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
//! Manually touch `mod.rs` before building. Cargo sees a modification time change and
//! recompiles the macro. No setup needed, but easy to forget.
//!
//! **3. `CARGO_INCREMENTAL=0 cargo build`**
//!
//! Disables incremental compilation for that build. Slower, but guaranteed to pick up
//! everything. Suitable as a one-off or in scripts.
//!
//! **4. `cargo clean`**
//!
//! A full clean build always works. Too slow for routine development.
//!
//! ## Why the library cannot fix this automatically
//!
//! The proper fix from inside the proc macro is `proc_macro::tracked_path::path`, which
//! registers a file or directory as a build dependency. Cargo then automatically
//! invalidates the cached expansion when the directory changes. This API is behind the
//! `track_path` nightly feature gate and is unavailable on stable Rust.
//! Until it stabilises, one of the workarounds above is necessary for discovery mode.

// The `build.rs` example needs its `fn main`.
#![allow(clippy::needless_doctest_main)]
