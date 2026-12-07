//! Guides for `scylla-rs-migrate`.
//!
//! | Guide | Contents |
//! |---|---|
//! | [`getting_started`] | Full setup: writing, registering, and running migrations |
//! | [`define_migrations`] | The macro: explicit list vs discovery mode, naming, what gets generated |
//! | [`safety`] | Distributed lock, schema hash, automatic rollback, consistency |
//! | [`migration_integrity`] | Checksums: what is detected, `ChecksumMismatch`, `revalidate` |
//! | [`incremental_builds`] | Discovery mode and the incremental compilation caveat |
//! | [`cli`] | CLI reference: `add`, `run`, `revalidate` |
//! | [`errors`] | Every `MigrationError` variant: cause and response |

pub mod cli;
pub mod define_migrations;
pub mod errors;
pub mod getting_started;
pub mod incremental_builds;
pub mod migration_integrity;
pub mod safety;
