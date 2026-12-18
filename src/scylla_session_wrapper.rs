use std::ops::{Deref, DerefMut};

use scylla::client::session::Session as InnerSession;
use scylla::errors::ExecutionError;
use scylla::response::query_result::QueryResult;
use scylla::serialize::batch::BatchValues;
use scylla::serialize::row::SerializeRow;
use scylla::statement::batch::Batch;
use scylla::statement::prepared::PreparedStatement;

use crate::metadata::MetadataConsistency;

/// Wrapper for Scylla's [`scylla::client::session::Session`] struct, adds extra logging to the execution of queries
pub struct Session {
    inner: InnerSession,
    metadata_consistency: MetadataConsistency,
}

impl Session {
    pub fn new(inner: InnerSession) -> Self {
        Self { inner, metadata_consistency: MetadataConsistency::default() }
    }

    /// Sets the consistency used for the migration metadata tables and the migration lock.
    /// Defaults to [`MetadataConsistency::Quorum`].
    #[must_use]
    pub fn with_metadata_consistency(mut self, metadata_consistency: MetadataConsistency) -> Self {
        self.metadata_consistency = metadata_consistency;
        self
    }

    /// Returns the consistency used for the migration metadata tables and the migration lock.
    pub fn metadata_consistency(&self) -> MetadataConsistency {
        self.metadata_consistency
    }

    pub fn get_ref(&self) -> &InnerSession {
        &self.inner
    }

    /// This function is a wrapped version of [`scylla::client::session::Session::execute_unpaged`]
    ///
    /// # Errors
    ///
    /// Returns `Err` if the underlying Scylla session returns an [`ExecutionError`].
    pub async fn execute(
        &self,
        statement: &PreparedStatement,
        values: impl SerializeRow,
    ) -> Result<QueryResult, ExecutionError> {
        let query_result = self.inner.execute_unpaged(statement, values).await;

        match query_result {
            Ok(result) => Ok(result),
            Err(result) => {
                #[cfg(debug_assertions)]
                log::error!(
                    "Error executing CQL statement: '{}': {:?}",
                    statement.get_statement(),
                    result
                );
                #[cfg(not(debug_assertions))]
                log::error!("Error executing PreparedStatement: {:?}", result);
                Err(result)
            }
        }
    }

    /// This function is a wrapped version of [`scylla::client::session::Session::batch`]
    ///
    /// # Errors
    ///
    /// Returns `Err` if the underlying Scylla session returns an [`ExecutionError`].
    pub async fn batch(
        &self,
        batch: &Batch,
        query_args: impl BatchValues,
    ) -> Result<QueryResult, ExecutionError> {
        let query_result = self.inner.batch(batch, query_args).await;

        match query_result {
            Ok(result) => Ok(result),
            Err(result) => {
                log::error!("Error executing batch query: {:?}", result);
                Err(result)
            }
        }
    }
}

// exposes scylla::client::session::Session transparently
impl Deref for Session {
    type Target = InnerSession;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Session {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}
