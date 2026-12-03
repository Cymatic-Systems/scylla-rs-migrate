use scylla::errors::{
    ExecutionError, IntoRowsResultError, MaybeFirstRowError, MetadataError, NewSessionError,
    PrepareError, RowsError, UseKeyspaceError,
};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum MigrationError {
    #[error(transparent)]
    QueryError(#[from] ExecutionError),

    #[error(transparent)]
    PrepareError(#[from] PrepareError),

    #[error(transparent)]
    NewSessionError(#[from] NewSessionError),

    #[error(transparent)]
    UseKeyspaceError(#[from] UseKeyspaceError),

    #[error(transparent)]
    MetadataError(#[from] MetadataError),

    #[error(transparent)]
    IntoRowsResultError(#[from] IntoRowsResultError),

    #[error(transparent)]
    RowsError(#[from] RowsError),

    #[error(transparent)]
    MaybeFirstRowError(#[from] MaybeFirstRowError),

    #[error("Error migrating: Schema does not match the expected value")]
    SchemaMismatch,

    #[error("Error migrating: Unable to get migration table data")]
    InvalidMigrationData,

    #[error("Error migrating: Unable to generate schema UUID")]
    InvalidSchemaUuid,

    #[error("Error verifying schema: Unable to find keyspace")]
    KeyspaceNotFound,

    #[error("Migration lock is held by another instance")]
    LockNotAcquired,

    #[error("Error serializing schema: {0}")]
    UnableToSerializeSchema(serde_json::Error),
}
