mod fixture_migrations;
mod helpers;

use helpers::prepared_session;
use rstest::rstest;
use scylla_rs_migrate::{metadata, migrate, MigrationError, Session, METADATA_KEYSPACE};

#[rstest]
#[tokio::test]
async fn migrate_runs_all_fixture_migrations_expect_ok(
    #[future(awt)] prepared_session: (Session, String),
) {
    // Given
    let (session, ks) = prepared_session;

    // When
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations::migrate_all)
        .await
        .expect("migrate failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(done.contains("v001_create_foo"), "v001 should be recorded");
    assert!(done.contains("v002_create_bar"), "v002 should be recorded");
}

#[rstest]
#[tokio::test]
async fn migrate_errors_when_lock_held_expect_lock_not_acquired(
    #[future(awt)] prepared_session: (Session, String),
) {
    // Given
    let (session, ks) = prepared_session;
    let lock = metadata::common::lock_schema_updates(&session, &ks, METADATA_KEYSPACE, 30)
        .await
        .expect("failed to acquire lock")
        .expect("lock should not already be held");

    // When
    let result = migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations::migrate_all).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::LockNotAcquired)),
        "expected LockNotAcquired, got {:?}",
        result
    );
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(done.is_empty(), "no migrations should have run while lock was held");

    metadata::common::unlock_schema_updates(&session, &ks, METADATA_KEYSPACE, lock)
        .await
        .expect("failed to release lock");
}

#[rstest]
#[tokio::test]
async fn migrate_releases_lock_on_failure_expect_error(
    #[future(awt)] prepared_session: (Session, String),
) {
    async fn always_fails(_session: &Session, _keyspace: &str, _metadata_keyspace: &str) -> Result<(), MigrationError> {
        Err(MigrationError::SchemaMismatch)
    }

    // Given
    let (session, ks) = prepared_session;
    let result = migrate(&session, &ks, 30, METADATA_KEYSPACE, always_fails).await;
    assert!(result.is_err(), "expected migrate to return an error");

    // When
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations::migrate_all)
        .await
        .expect("second migrate failed, lock may not have been released");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(done.contains("v001_create_foo"), "v001 should be recorded after second run");
    assert!(done.contains("v002_create_bar"), "v002 should be recorded after second run");
}
