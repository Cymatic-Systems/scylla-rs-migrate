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

    #[error("Migration lock expired or was taken over before the run finished; another instance may have run migrations concurrently")]
    LockExpired,

    #[error("Invalid lock timeout {0}: must be between 1 and 630720000 seconds")]
    InvalidLockTimeout(i64),

    #[error("Invalid value '{value}' for environment variable {name}")]
    InvalidEnvironmentVariable { name: &'static str, value: String },

    #[error("Migration '{0}' source has changed since it was applied; editing applied migrations is not allowed")]
    ChecksumMismatch(String),

    #[error("Migration '{0}' has not been applied and cannot be revalidated")]
    MigrationNotFound(String),

    #[error("Migration '{tag}' was inserted out of order: '{applied_after}' has already been applied")]
    OutOfOrder { tag: String, applied_after: String },

    #[error("Migration '{0}' was applied to this keyspace but is not present in the current binary; it may have been renamed or deleted")]
    MissingMigration(String),

    #[error("Migration '{0}' previously failed without a successful rollback; manual intervention is required before migrations can proceed")]
    PreviouslyFailedMigration(String),

    #[error("Error serializing schema: {0}")]
    UnableToSerializeSchema(serde_json::Error),

    #[error("Invalid metadata keyspace name '{0}': only ASCII letters, digits, and underscores are permitted")]
    InvalidMetadataKeyspace(String),

    #[error(
        "No migration history found in '{metadata_keyspace}' for keyspace '{keyspace}', \
         but '{keyspace}' already contains tables. If it was previously migrated under a \
         different metadata keyspace, correct your configuration. To adopt an existing \
         unmanaged schema, insert migration records manually before calling migrate."
    )]
    PotentiallyUnmanagedKeyspace { keyspace: String, metadata_keyspace: String },

    #[error("Metadata schema version in database ({stored}) is newer than this library supports ({supported}); upgrade the library")]
    MetadataSchemaVersionTooNew { stored: i32, supported: i32 },
}
