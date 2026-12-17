mod helpers;

use helpers::{bare_session_for, fresh_keyspace, prepared_session_for, Backend};
use rstest::rstest;
use scylla::statement::batch::Batch;
use scylla_rs_migrate::{metadata, MigrationError, METADATA_KEYSPACE};
use uuid::Uuid;

#[rstest]
#[tokio::test]
async fn schema_check_passes_after_setup_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let result = metadata::common::check_schema_consistency(&session, &ks, METADATA_KEYSPACE).await;

    // Then
    result.expect("schema check should pass immediately after setup");
}

#[rstest]
#[case("CREATE TABLE {}.drift_table (id uuid PRIMARY KEY)")]
#[case("CREATE TYPE {}.drift_type (field1 text, field2 int)")]
#[tokio::test]
async fn schema_check_fails_after_manual_change_expect_error(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
    #[case] cql_template: &'static str,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let cql = cql_template.replace("{}", &ks);
    session.query_unpaged(cql, &[]).await.expect("schema change failed");
    let result = metadata::common::check_schema_consistency(&session, &ks, METADATA_KEYSPACE).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::SchemaMismatch)),
        "expected SchemaMismatch, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn check_schema_consistency_before_setup_expect_error(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await;
    let ks = fresh_keyspace();

    // When
    let result = metadata::common::check_schema_consistency(&session, &ks, METADATA_KEYSPACE).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::KeyspaceNotFound)),
        "expected KeyspaceNotFound for uninitialized keyspace, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn lock_prevents_second_acquire_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let first = metadata::common::lock_schema_updates(&session, &ks, METADATA_KEYSPACE, 300)
        .await
        .expect("first lock failed");

    // When
    let second = metadata::common::lock_schema_updates(&session, &ks, METADATA_KEYSPACE, 300)
        .await
        .expect("second lock query failed");

    // Then
    assert!(first.is_some(), "first lock should succeed");
    assert!(second.is_none(), "second lock should be rejected");

    metadata::common::unlock_schema_updates(&session, &ks, METADATA_KEYSPACE, first.expect("first lock should be Some"))
        .await
        .expect("cleanup unlock failed");
}

#[rstest]
#[tokio::test]
async fn unlock_releases_lock_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let lock = metadata::common::lock_schema_updates(&session, &ks, METADATA_KEYSPACE, 300)
        .await
        .expect("lock failed")
        .expect("lock should be acquired");

    // When
    metadata::common::unlock_schema_updates(&session, &ks, METADATA_KEYSPACE, lock)
        .await
        .expect("unlock failed");
    let reacquire = metadata::common::lock_schema_updates(&session, &ks, METADATA_KEYSPACE, 300)
        .await
        .expect("reacquire query failed");

    // Then
    assert!(reacquire.is_some(), "lock should be re-acquirable after unlock");

    metadata::common::unlock_schema_updates(&session, &ks, METADATA_KEYSPACE, reacquire.expect("re-acquired lock should be Some"))
        .await
        .expect("cleanup unlock failed");
}

#[rstest]
#[tokio::test]
async fn unlock_with_wrong_uuid_expect_not_applied(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let lock = metadata::common::lock_schema_updates(&session, &ks, METADATA_KEYSPACE, 300)
        .await
        .expect("lock failed")
        .expect("lock should be acquired");

    // When
    let wrong_uuid = Uuid::new_v4();
    let released = metadata::common::unlock_schema_updates(&session, &ks, METADATA_KEYSPACE, wrong_uuid)
        .await
        .expect("unlock query failed");

    // Then
    assert!(!released, "unlock with wrong UUID should not release the lock");

    metadata::common::unlock_schema_updates(&session, &ks, METADATA_KEYSPACE, lock)
        .await
        .expect("cleanup unlock failed");
}

#[rstest]
#[tokio::test]
async fn session_get_ref_exposes_inner_session(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    let session = bare_session_for(backend).await;
    let _ = session.get_ref().get_cluster_state();
}

#[rstest]
#[tokio::test]
async fn session_deref_mut_exposes_mutable_inner(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    use std::ops::DerefMut;
    let mut session = bare_session_for(backend).await;
    let _ = session.deref_mut();
}

#[rstest]
#[tokio::test]
async fn session_batch_executes_successfully(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, _ks) = prepared_session_for(backend).await;
    session
        .query_unpaged("CREATE TABLE IF NOT EXISTS batch_test (id uuid PRIMARY KEY)", &[])
        .await
        .expect("table creation failed");
    let prepared = session
        .prepare("INSERT INTO batch_test (id) VALUES (?)")
        .await
        .expect("prepare failed");

    // When
    let mut batch = Batch::default();
    batch.append_statement(prepared);

    // Then
    session
        .batch(&batch, ((Uuid::new_v4(),),))
        .await
        .expect("batch execution failed");
}

#[rstest]
#[tokio::test]
// Cassandra 4 ships with materialized_views_enabled=false in cassandra.yaml and there is no
// Docker env-var override for it, so this test is ScyllaDB-only.
async fn schema_detects_materialized_view(
    #[values(Backend::ScyllaDB)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let initial = metadata::common::compute_current_schema_uuid(&session, &ks)
        .await
        .expect("initial schema UUID failed");

    // When
    session
        .query_unpaged("CREATE TABLE mv_base (id uuid, col text, PRIMARY KEY (id))", &[])
        .await
        .expect("base table creation failed");
    session
        .query_unpaged(
            "CREATE MATERIALIZED VIEW mv_view AS \
             SELECT id, col FROM mv_base \
             WHERE col IS NOT NULL AND id IS NOT NULL \
             PRIMARY KEY (col, id)",
            &[],
        )
        .await
        .expect("materialized view creation failed");

    // Then
    let after = metadata::common::compute_current_schema_uuid(&session, &ks)
        .await
        .expect("post-change schema UUID failed");
    assert_ne!(initial, after, "schema UUID should change after adding a materialized view");
}

#[rstest]
#[tokio::test]
async fn check_schema_consistency_returns_invalid_data_when_metadata_row_deleted_expect_error(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    session
        .query_unpaged(
            format!("DELETE FROM {METADATA_KEYSPACE}.migrations_metadata WHERE ks = '{ks}'"),
            &[],
        )
        .await
        .expect("delete failed");

    // When
    let result = metadata::common::check_schema_consistency(&session, &ks, METADATA_KEYSPACE).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::InvalidMigrationData)),
        "expected InvalidMigrationData when metadata row is missing, got {:?}",
        result
    );
}
