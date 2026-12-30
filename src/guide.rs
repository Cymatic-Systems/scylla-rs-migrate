//! Guides for `scylla-rs-migrate`.
//!
//! | Guide | Contents |
//! |---|---|
//! | [`getting_started`] | Full setup: writing, registering, and running migrations |
//! | [`existing_databases`] | Adopting an existing schema: dump, write initial migration, baseline |
//! | [`best_practices`] | Self-contained scripts, defensive `down`, idempotent `up`, immutability |
//! | [`define_migrations`] | The macro: explicit list vs discovery mode, naming, what gets generated |
//! | [`safety`] | Distributed lock, schema hash, automatic rollback, consistency |
//! | [`migration_integrity`] | Checksums: what is detected, `ChecksumMismatch`, `revalidate` |
//! | [`incremental_builds`] | Discovery mode: why new files need a rebuild and how to trigger it |
//! | [`cli`] | CLI reference: `add`, `run`, `rollback`, `baseline`, `status`, `accept-schema`, `revalidate`, `revalidate-all` |
//! | [`errors`] | Every `MigrationError` variant: cause and response |

pub mod best_practices;
pub mod existing_databases;
pub mod cli;
pub mod define_migrations;
pub mod errors;
pub mod getting_started;
pub mod incremental_builds;
pub mod migration_integrity;
pub mod safety;
