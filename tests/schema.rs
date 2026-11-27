mod helpers;

use helpers::{bare_session, fresh_keyspace, prepared_session};
use rstest::rstest;
use scylla_rs_migrate::{metadata, MigrationError, Session};
use uuid::Uuid;

#[rstest]
#[tokio::test]
async fn schema_check_passes_after_setup_expect_ok(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;

    // When
    let result = metadata::common::check_schema_consistency(&session, &ks).await;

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
    let result = metadata::common::check_schema_consistency(&session, &ks).await;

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
    let result = metadata::common::check_schema_consistency(&session, &ks).await;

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
    let first = metadata::common::lock_schema_updates(&session, &ks, 300)
        .await
        .expect("first lock failed");

    // When
    let second = metadata::common::lock_schema_updates(&session, &ks, 300)
        .await
        .expect("second lock query failed");

    // Then
    assert!(first.is_some(), "first lock should succeed");
    assert!(second.is_none(), "second lock should be rejected");

    metadata::common::unlock_schema_updates(&session, &ks, first.expect("first lock should be Some"))
        .await
        .expect("cleanup unlock failed");
}

#[rstest]
#[tokio::test]
async fn unlock_releases_lock_expect_ok(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;
    let lock = metadata::common::lock_schema_updates(&session, &ks, 300)
        .await
        .expect("lock failed")
        .expect("lock should be acquired");

    // When
    metadata::common::unlock_schema_updates(&session, &ks, lock)
        .await
        .expect("unlock failed");
    let reacquire = metadata::common::lock_schema_updates(&session, &ks, 300)
        .await
        .expect("reacquire query failed");

    // Then
    assert!(reacquire.is_some(), "lock should be re-acquirable after unlock");

    metadata::common::unlock_schema_updates(&session, &ks, reacquire.expect("re-acquired lock should be Some"))
        .await
        .expect("cleanup unlock failed");
}

#[rstest]
#[tokio::test]
async fn unlock_with_wrong_uuid_expect_not_applied(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;
    let lock = metadata::common::lock_schema_updates(&session, &ks, 300)
        .await
        .expect("lock failed")
        .expect("lock should be acquired");

    // When
    let wrong_uuid = Uuid::new_v4();
    let released = metadata::common::unlock_schema_updates(&session, &ks, wrong_uuid)
        .await
        .expect("unlock query failed");

    // Then
    assert!(!released, "unlock with wrong UUID should not release the lock");

    metadata::common::unlock_schema_updates(&session, &ks, lock)
        .await
        .expect("cleanup unlock failed");
}
