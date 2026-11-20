use scylla::cql_to_rust::FromRowError;
use scylla::transport::errors::QueryError;
use scylla::transport::query_result::{
    MaybeFirstRowTypedError, RowsExpectedError, RowsNotExpectedError,
};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum MigrationError {
    #[error(transparent)]
    QueryError(#[from] QueryError),

    #[error(transparent)]
    FromRowError(#[from] FromRowError),

    #[error(transparent)]
    RowsExpectedError(#[from] RowsExpectedError),

    #[error(transparent)]
    RowsNotExpectedError(#[from] RowsNotExpectedError),

    #[error(transparent)]
    MaybeFirstRowTypedError(#[from] MaybeFirstRowTypedError),

    #[error("Error migrating: Schema does not match the expected value")]
    SchemaMismatch,

    #[error("Error migrating: Unable to get migration table data")]
    InvalidMigrationData,

    #[error("Error migrating: Unable to generate schema UUID")]
    InvalidSchemaUuid,

    #[error("Error verifying schema: Unable to find keyspace")]
    KeyspaceNotFound,

    #[error("Error verifying schema: Fetching schema was disabled in SessionConfig")]
    UnableToGetSchema,

    #[error("Error serializing schema: {0}")]
    UnableToSerializeSchema(serde_json::Error),
}
