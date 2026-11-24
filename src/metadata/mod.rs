pub mod common;
pub mod migration_errors;
pub(crate) mod schema_utils;
pub mod setup;

pub const METADATA_KEYSPACE: &str = "scylla_rs_migrate";
