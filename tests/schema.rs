mod helpers;

use helpers::{bare_session, fresh_keyspace, prepared_session};
use rstest::rstest;
use scylla::statement::batch::Batch;
use scylla_rs_migrate::{metadata, MigrationError, Session, METADATA_KEYSPACE};
use uuid::Uuid;

#[rstest]
#[tokio::test]
async fn schema_check_passes_after_setup_expect_ok(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;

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
    #[future(awt)] prepared_session: (Session, String),
    #[case] cql_template: &'static str,
) {
    // Given
    let (session, ks) = prepared_session;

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
    #[future(awt)] bare_session: Session,
    fresh_keyspace: String,
) {
    // Given
    let (session, ks) = (bare_session, fresh_keyspace);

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
async fn lock_prevents_second_acquire_expect_ok(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;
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
async fn unlock_releases_lock_expect_ok(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;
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
async fn unlock_with_wrong_uuid_expect_not_applied(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;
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
async fn session_get_ref_exposes_inner_session(#[future(awt)] bare_session: Session) {
    // Given
    let session = bare_session;

    // When
    let inner = session.get_ref();

    // Then
    let _ = inner.get_cluster_state();
}

#[rstest]
#[tokio::test]
async fn session_deref_mut_exposes_mutable_inner(#[future(awt)] bare_session: Session) {
    use std::ops::DerefMut;

    // Given
    let mut session = bare_session;

    // When / Then
    let _ = session.deref_mut();
}

#[rstest]
#[tokio::test]
async fn session_batch_executes_successfully(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, _ks) = prepared_session;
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
async fn schema_detects_materialized_view(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;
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
