pub mod common;
pub mod migration_errors;
pub(crate) mod schema_utils;
pub mod setup;

pub const METADATA_KEYSPACE: &str = "scylla_rs_migrate";

/// Consistency level used for every read and write of the migration metadata tables.
///
/// All metadata statements must use the same level so reads are guaranteed to observe
/// earlier writes, including across datacenters.
pub(crate) const METADATA_CONSISTENCY: scylla::statement::Consistency =
    scylla::statement::Consistency::Quorum;
