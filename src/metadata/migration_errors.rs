use scylla::errors::{
    DeserializationError, ExecutionError, IntoRowsResultError, MaybeFirstRowError, MetadataError,
    NewSessionError, PrepareError, RowsError, UseKeyspaceError,
};
use thiserror::Error;

#[derive(Error, Debug)]
#[non_exhaustive]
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

    #[error(transparent)]
    DeserializationError(#[from] DeserializationError),

    #[error(
        "Schema of keyspace '{keyspace}' does not match the version recorded by the last migration run: {}",
        describe_differences(differences)
    )]
    SchemaMismatch { keyspace: String, differences: Vec<String> },

    #[error("Invalid migration metadata: {0}")]
    InvalidMigrationData(String),

    #[error("Keyspace '{0}' does not exist; create it before running migrations")]
    KeyspaceNotFound(String),

    #[error(
        "Migration lock for keyspace '{keyspace}' is held by {}",
        holder.as_deref().unwrap_or("another instance")
    )]
    LockNotAcquired { keyspace: String, holder: Option<String> },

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

    #[error(
        "Migration '{tag}' failed and its rollback failed too, so it is recorded as FAILED and needs manual intervention. \
         up error: {up_error}; down error: {down_error}"
    )]
    RollbackFailed {
        tag: String,
        up_error: Box<MigrationError>,
        #[source]
        down_error: Box<MigrationError>,
    },

    #[error("Error serializing schema: {0}")]
    UnableToSerializeSchema(#[source] serde_json::Error),

    #[error(
        "Invalid keyspace name '{0}': use 1 to 48 lowercase ASCII letters, digits and underscores, starting with a letter"
    )]
    InvalidKeyspaceName(String),

    #[error(
        "No migration history found in '{metadata_keyspace}' for keyspace '{keyspace}', \
         but '{keyspace}' already contains tables. If it was previously migrated under a \
         different metadata keyspace, correct your configuration. To adopt an existing \
         schema, record its migrations with `scylla-rs-migrate baseline`."
    )]
    PotentiallyUnmanagedKeyspace { keyspace: String, metadata_keyspace: String },

    #[error("Metadata schema version in database ({stored}) is newer than this library supports ({supported}); upgrade the library")]
    MetadataSchemaVersionTooNew { stored: i32, supported: i32 },
}

fn describe_differences(differences: &[String]) -> String {
    if differences.is_empty() {
        "no stored snapshot to compare against".to_owned()
    } else {
        differences.join("; ")
    }
}
