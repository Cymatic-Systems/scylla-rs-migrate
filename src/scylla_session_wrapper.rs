use std::ops::{Deref, DerefMut};

use scylla::batch::Batch;
use scylla::prepared_statement::PreparedStatement;
use scylla::serialize::batch::BatchValues;
use scylla::serialize::row::SerializeRow;
use scylla::transport::errors::QueryError;
use scylla::{Bytes, QueryResult};

/// Wrapper for Scylla's [`scylla::Session`] struct, adds extra logging to the execution of queries
pub struct Session {
    inner: scylla::Session,
}

impl Session {
    pub fn new(inner: scylla::Session) -> Self {
        Self { inner }
    }

    pub fn get_ref(&self) -> &scylla::Session {
        &self.inner
    }

    /// This function is a wrapped version of [`scylla::Session::execute`]
    pub async fn execute(
        &self,
        statement: &PreparedStatement,
        values: impl SerializeRow,
    ) -> Result<QueryResult, QueryError> {
        let query_result = self.inner.execute(statement, values).await;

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

    /// This function is a wrapped version of [`scylla::Session::execute_paged`]
    pub async fn execute_paged(
        &self,
        prepared: &PreparedStatement,
        values: impl SerializeRow,
        paging_state: Option<Bytes>,
    ) -> Result<QueryResult, QueryError> {
        let query_result = self
            .inner
            .execute_paged(prepared, values, paging_state)
            .await;

        match query_result {
            Ok(result) => Ok(result),
            Err(result) => {
                #[cfg(debug_assertions)]
                log::error!(
                    "Error executing CQL statement: '{}': {:?}",
                    prepared.get_statement(),
                    result
                );
                #[cfg(not(debug_assertions))]
                log::error!("Error executing PreparedStatement: {:?}", result);
                Err(result)
            }
        }
    }

    /// This function is a wrapped version of [`scylla::Session::batch`]
    pub async fn batch(
        &self,
        batch: &Batch,
        query_args: impl BatchValues,
    ) -> Result<QueryResult, QueryError> {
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

// exposes scylla:Session transparently
impl Deref for Session {
    type Target = scylla::Session;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Session {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}
