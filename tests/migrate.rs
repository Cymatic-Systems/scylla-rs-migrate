mod fixture_migrations;
mod fixture_migrations_empty;
mod fixture_migrations_many;
mod helpers;

use helpers::{bare_session_for, fresh_keyspace, new_keyspace, prepared_session_for, Backend};
use rstest::rstest;
use scylla_rs_migrate::{
    check_missing_migrations, execute_statements, metadata, migrate, migrate_partial, rollback,
    run_migration, MetadataConsistency, MigrationError, Session, METADATA_KEYSPACE,
};
use std::time::Duration;

#[rstest]
#[tokio::test]
async fn migrate_runs_all_fixture_migrations_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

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
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let lock = metadata::common::lock_schema_updates(&session, &ks, METADATA_KEYSPACE, 30)
        .await
        .expect("failed to acquire lock")
        .expect("lock should not already be held");

    // When
    let result = migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations::migrate_all).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::LockNotAcquired { .. })),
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
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    async fn always_fails(
        _session: &Session,
        _keyspace: &str,
        _metadata_keyspace: &str,
    ) -> Result<(), MigrationError> {
        Err(MigrationError::InvalidMigrationData("always fails".to_owned()))
    }

    // Given
    let (session, ks) = prepared_session_for(backend).await;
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

// --- Multi-phase migration test ---

#[rstest]
#[tokio::test]
async fn migrate_second_phase_skips_already_applied_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    async fn up_foo(session: &Session) -> Result<(), MigrationError> {
        execute_statements(session, "CREATE TABLE IF NOT EXISTS phase_foo (id uuid PRIMARY KEY)")
            .await
    }
    async fn down_foo(session: &Session) -> Result<(), MigrationError> {
        execute_statements(session, "DROP TABLE IF EXISTS phase_foo").await
    }
    async fn up_bar(session: &Session) -> Result<(), MigrationError> {
        execute_statements(session, "CREATE TABLE IF NOT EXISTS phase_bar (id uuid PRIMARY KEY)")
            .await
    }
    async fn down_bar(session: &Session) -> Result<(), MigrationError> {
        execute_statements(session, "DROP TABLE IF EXISTS phase_bar").await
    }

    async fn phase1(session: &Session, ks: &str, meta_ks: &str) -> Result<(), MigrationError> {
        check_missing_migrations(session, ks, meta_ks, &["v001_foo"]).await?;
        run_migration(session, ks, meta_ks, "v001_foo", up_foo, down_foo, "source_foo").await
    }

    async fn phase2(session: &Session, ks: &str, meta_ks: &str) -> Result<(), MigrationError> {
        check_missing_migrations(session, ks, meta_ks, &["v001_foo", "v002_bar"]).await?;
        run_migration(session, ks, meta_ks, "v001_foo", up_foo, down_foo, "source_foo").await?;
        run_migration(session, ks, meta_ks, "v002_bar", up_bar, down_bar, "source_bar").await
    }

    let (session, ks) = prepared_session_for(backend).await;

    // Phase 1: first deploy, only v001 exists
    migrate(&session, &ks, 30, METADATA_KEYSPACE, phase1)
        .await
        .expect("phase 1 failed");

    let after_phase1 =
        metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
            .await
            .expect("fetch after phase 1 failed");
    assert!(after_phase1.contains("v001_foo"), "v001 should be recorded after phase 1");
    assert!(!after_phase1.contains("v002_bar"), "v002 should not exist yet after phase 1");

    // Phase 2: second deploy, v001 already applied, v002 is new
    migrate(&session, &ks, 30, METADATA_KEYSPACE, phase2)
        .await
        .expect("phase 2 failed");

    let after_phase2 =
        metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
            .await
            .expect("fetch after phase 2 failed");
    assert!(after_phase2.contains("v001_foo"), "v001 should still be recorded after phase 2");
    assert!(after_phase2.contains("v002_bar"), "v002 should be recorded after phase 2");
    assert_eq!(after_phase2.len(), 2, "v001 must not be duplicated");
}

// --- Concurrent lock test ---

#[rstest]
#[tokio::test]
async fn migrate_concurrent_exactly_one_succeeds_expect_lock_not_acquired(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Sleep inside migrate_all so the lock is held long enough for the concurrent
    // caller to reach its own lock attempt before the holder releases.
    async fn slow_migrate_all(
        session: &Session,
        ks: &str,
        meta_ks: &str,
    ) -> Result<(), MigrationError> {
        tokio::time::sleep(Duration::from_millis(100)).await;
        fixture_migrations::migrate_all(session, ks, meta_ks).await
    }

    let (session, ks) = prepared_session_for(backend).await;

    let (r1, r2) = tokio::join!(
        migrate(&session, &ks, 30, METADATA_KEYSPACE, slow_migrate_all),
        migrate(&session, &ks, 30, METADATA_KEYSPACE, slow_migrate_all),
    );

    let results = [r1, r2];
    let ok_count = results.iter().filter(|r| r.is_ok()).count();
    let lock_err_count = results
        .iter()
        .filter(|r| matches!(r, Err(MigrationError::LockNotAcquired { .. })))
        .count();

    assert_eq!(ok_count, 1, "exactly one migrate call should succeed");
    assert_eq!(lock_err_count, 1, "exactly one migrate call should get LockNotAcquired");

    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 2, "no migration should be duplicated");
}

// --- Macro fixture coverage ---

#[rstest]
#[tokio::test]
async fn migrate_empty_migrations_list_is_noop_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_empty::migrate_all)
        .await
        .expect("migrate with empty list failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(done.is_empty(), "no migrations should be recorded for an empty list");
}

#[rstest]
#[tokio::test]
async fn migrate_many_migrations_all_applied_in_order_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("migrate with 3 migrations failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 3, "all three migrations should be recorded");
    assert!(done.contains("v001_alpha"));
    assert!(done.contains("v002_beta"));
    assert!(done.contains("v003_gamma"));
}

// Partial apply

#[rstest]
#[tokio::test]
async fn migrate_partial_applies_only_n_pending_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_up)
        .await
        .expect("partial migrate failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 1, "only 1 migration should be applied");
    assert!(done.contains("v001_alpha"), "v001 should be the first applied");
    assert!(!done.contains("v002_beta"), "v002 should not be applied yet");
    assert!(!done.contains("v003_gamma"), "v003 should not be applied yet");
}

#[rstest]
#[tokio::test]
async fn migrate_partial_applies_remaining_on_second_call_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_up)
        .await
        .expect("first partial migrate failed");

    // When
    migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 2, fixture_migrations_many::migrate_up)
        .await
        .expect("second partial migrate failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 3, "all 3 migrations should now be applied");
}

#[rstest]
#[tokio::test]
async fn migrate_partial_with_count_exceeding_pending_applies_all_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 100, fixture_migrations_many::migrate_up)
        .await
        .expect("partial migrate failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 3, "all pending migrations should be applied when count > pending");
}

#[rstest]
#[tokio::test]
async fn migrate_partial_after_failed_migration_expect_previously_failed_migration(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let _ = run_migration(&session, &ks, METADATA_KEYSPACE, "v001_alpha", up_fails, up_fails, "fn v001() {}").await;

    // When
    let result = migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_up).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::PreviouslyFailedMigration(ref tag)) if tag == "v001_alpha"),
        "expected PreviouslyFailedMigration, got {:?}",
        result
    );
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(!done.contains("v002_beta"), "v002 must not run after a failed migration");
}

#[rstest]
#[tokio::test]
async fn migrate_partial_after_edited_applied_migration_expect_checksum_mismatch(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_up)
        .await
        .expect("first partial migrate failed");
    metadata::common::update_migration_checksum(&session, &ks, METADATA_KEYSPACE, "v001_alpha", "edited")
        .await
        .expect("checksum update failed");

    // When
    let result = migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_up).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::ChecksumMismatch(ref tag)) if tag == "v001_alpha"),
        "expected ChecksumMismatch, got {:?}",
        result
    );
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(!done.contains("v002_beta"), "v002 must not run after a checksum mismatch");
}

// Partial rollback

#[rstest]
#[tokio::test]
async fn rollback_removes_last_applied_migration_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("migrate failed");

    // When
    rollback(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_down)
        .await
        .expect("rollback failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 2, "2 migrations should remain after rolling back 1");
    assert!(done.contains("v001_alpha"), "v001 should remain");
    assert!(done.contains("v002_beta"), "v002 should remain");
    assert!(!done.contains("v003_gamma"), "v003 should be rolled back");
}

#[rstest]
#[tokio::test]
async fn rollback_removes_last_n_applied_migrations_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("migrate failed");

    // When
    rollback(&session, &ks, 30, METADATA_KEYSPACE, 2, fixture_migrations_many::migrate_down)
        .await
        .expect("rollback 2 failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 1, "1 migration should remain after rolling back 2");
    assert!(done.contains("v001_alpha"), "v001 should remain");
}

#[rstest]
#[tokio::test]
async fn rollback_with_count_exceeding_applied_rolls_back_all_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("migrate failed");

    // When
    rollback(&session, &ks, 30, METADATA_KEYSPACE, 100, fixture_migrations_many::migrate_down)
        .await
        .expect("rollback all failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(done.is_empty(), "all migrations should be rolled back when count > applied");
}

#[rstest]
#[tokio::test]
async fn rollback_then_reapply_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("first migrate failed");
    rollback(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_down)
        .await
        .expect("rollback failed");

    // When
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("re-apply failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 3, "all 3 should be applied after re-apply");
}

#[rstest]
#[tokio::test]
async fn migrate_many_second_run_is_noop_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("first run failed");

    // When
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("second run failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 3, "repeated migrate must not duplicate records");
}

#[rstest]
#[tokio::test]
async fn migrate_errors_with_invalid_metadata_keyspace_expect_invalid_keyspace_name(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await;
    let ks = fresh_keyspace();

    // When
    let result = migrate(&session, &ks, 30, "invalid-keyspace!", fixture_migrations::migrate_all).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::InvalidKeyspaceName(_))),
        "expected InvalidKeyspaceName, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn migrate_errors_when_keyspace_has_tables_without_migrations_expect_potentially_unmanaged(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await;
    let ks = fresh_keyspace();
    session
        .query_unpaged(
            format!("CREATE KEYSPACE IF NOT EXISTS {ks} WITH replication = {{'class': 'SimpleStrategy', 'replication_factor': 1}}"),
            &[],
        )
        .await
        .expect("keyspace creation failed");
    session
        .query_unpaged(format!("CREATE TABLE {ks}.preexisting (id uuid PRIMARY KEY)"), &[])
        .await
        .expect("table creation failed");

    // When
    let result = migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations::migrate_all).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::PotentiallyUnmanagedKeyspace { .. })),
        "expected PotentiallyUnmanagedKeyspace, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn migrate_partial_errors_when_keyspace_has_tables_without_migrations_expect_potentially_unmanaged(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await;
    let ks = fresh_keyspace();
    session
        .query_unpaged(
            format!("CREATE KEYSPACE IF NOT EXISTS {ks} WITH replication = {{'class': 'SimpleStrategy', 'replication_factor': 1}}"),
            &[],
        )
        .await
        .expect("keyspace creation failed");
    session
        .query_unpaged(format!("CREATE TABLE {ks}.preexisting (id uuid PRIMARY KEY)"), &[])
        .await
        .expect("table creation failed");

    // When
    let result = migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_up).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::PotentiallyUnmanagedKeyspace { .. })),
        "expected PotentiallyUnmanagedKeyspace, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn migrate_partial_errors_when_lock_held_expect_lock_not_acquired(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let lock = metadata::common::lock_schema_updates(&session, &ks, METADATA_KEYSPACE, 30)
        .await
        .expect("failed to acquire lock")
        .expect("lock should not already be held");

    // When
    let result = migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_up).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::LockNotAcquired { .. })),
        "expected LockNotAcquired, got {:?}",
        result
    );
    metadata::common::unlock_schema_updates(&session, &ks, METADATA_KEYSPACE, lock)
        .await
        .expect("failed to release lock");
}

#[rstest]
#[tokio::test]
async fn migrate_partial_releases_lock_on_failure_expect_error(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    async fn always_fails(
        _session: &Session,
        _keyspace: &str,
        _metadata_keyspace: &str,
        _count: usize,
    ) -> Result<(), MigrationError> {
        Err(MigrationError::InvalidMigrationData("always fails".to_owned()))
    }

    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let result = migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 1, always_fails).await;
    assert!(result.is_err(), "expected migrate_partial to return an error");

    // When
    migrate_partial(&session, &ks, 30, METADATA_KEYSPACE, 100, fixture_migrations_many::migrate_up)
        .await
        .expect("second migrate_partial failed, lock may not have been released");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 3, "all migrations should be applied after lock release");
}

#[rstest]
#[tokio::test]
async fn rollback_errors_when_lock_held_expect_lock_not_acquired(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("setup migrate failed");
    let lock = metadata::common::lock_schema_updates(&session, &ks, METADATA_KEYSPACE, 30)
        .await
        .expect("failed to acquire lock")
        .expect("lock should not already be held");

    // When
    let result = rollback(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_down).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::LockNotAcquired { .. })),
        "expected LockNotAcquired, got {:?}",
        result
    );
    metadata::common::unlock_schema_updates(&session, &ks, METADATA_KEYSPACE, lock)
        .await
        .expect("failed to release lock");
}

#[rstest]
#[tokio::test]
async fn rollback_releases_lock_on_failure_expect_error(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    async fn always_fails(
        _session: &Session,
        _keyspace: &str,
        _metadata_keyspace: &str,
        _count: usize,
    ) -> Result<(), MigrationError> {
        Err(MigrationError::InvalidMigrationData("always fails".to_owned()))
    }

    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("setup migrate failed");
    let result = rollback(&session, &ks, 30, METADATA_KEYSPACE, 1, always_fails).await;
    assert!(result.is_err(), "expected rollback to return an error");

    // When
    rollback(&session, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_down)
        .await
        .expect("second rollback failed, lock may not have been released");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 2, "one migration should be rolled back after lock release");
}

// Lock handling and failure recovery

async fn up_creates_table(session: &Session) -> Result<(), MigrationError> {
    execute_statements(session, "CREATE TABLE IF NOT EXISTS recovery_a (id uuid PRIMARY KEY)").await
}

async fn down_drops_table(session: &Session) -> Result<(), MigrationError> {
    execute_statements(session, "DROP TABLE IF EXISTS recovery_a").await
}

async fn up_fails(_session: &Session) -> Result<(), MigrationError> {
    Err(MigrationError::InvalidMigrationData("up failed".to_owned()))
}

async fn down_noop(_session: &Session) -> Result<(), MigrationError> {
    Ok(())
}

async fn first_succeeds_second_fails(s: &Session, ks: &str, mks: &str) -> Result<(), MigrationError> {
    run_migration(s, ks, mks, "r001", up_creates_table, down_drops_table, "fn r001() {}").await?;
    run_migration(s, ks, mks, "r002", up_fails, down_noop, "fn r002() {}").await
}

async fn only_first(s: &Session, ks: &str, mks: &str) -> Result<(), MigrationError> {
    run_migration(s, ks, mks, "r001", up_creates_table, down_drops_table, "fn r001() {}").await
}

#[rstest]
#[tokio::test]
async fn migrate_after_partially_failed_run_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let first = migrate(&session, &ks, 30, METADATA_KEYSPACE, first_succeeds_second_fails).await;

    // When
    let second = migrate(&session, &ks, 30, METADATA_KEYSPACE, only_first).await;

    // Then
    assert!(matches!(first, Err(MigrationError::InvalidMigrationData(_))), "got {first:?}");
    second.expect("second run should not report SchemaMismatch");
}

#[rstest]
#[tokio::test]
async fn migrate_releases_lock_after_schema_mismatch_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate(&session, &ks, 30, METADATA_KEYSPACE, only_first).await.expect("migrate failed");
    session
        .query_unpaged(format!("CREATE TABLE {ks}.out_of_band (id uuid PRIMARY KEY)"), &[])
        .await
        .expect("manual DDL failed");

    // When
    let result = migrate(&session, &ks, 30, METADATA_KEYSPACE, only_first).await;

    // Then
    assert!(
        matches!(&result, Err(MigrationError::SchemaMismatch { differences, .. }) if differences == &["added tables.out_of_band"]),
        "got {result:?}"
    );
    let lock = metadata::common::lock_schema_updates(&session, &ks, METADATA_KEYSPACE, 30)
        .await
        .expect("lock query failed")
        .expect("lock should have been released after SchemaMismatch");
    metadata::common::unlock_schema_updates(&session, &ks, METADATA_KEYSPACE, lock)
        .await
        .expect("failed to release lock");
}

#[rstest]
#[tokio::test]
async fn rollback_on_fresh_session_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("migrate failed");
    let fresh = bare_session_for(backend).await;

    // When
    rollback(&fresh, &ks, 30, METADATA_KEYSPACE, 1, fixture_migrations_many::migrate_down)
        .await
        .expect("rollback on a session without USE <keyspace> failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(!done.contains("v003_gamma"), "v003 should be rolled back");
}

#[rstest]
#[case(0)]
#[case(-5)]
#[tokio::test]
async fn migrate_rejects_invalid_lock_timeout_expect_invalid_lock_timeout(
    #[values(Backend::ScyllaDB)] backend: Backend,
    #[case] ttl: i64,
) {
    // Given
    let session = bare_session_for(backend).await;
    let ks = fresh_keyspace();

    // When
    let result = migrate(&session, &ks, ttl, METADATA_KEYSPACE, only_first).await;

    // Then
    assert!(matches!(result, Err(MigrationError::InvalidLockTimeout(v)) if v == ttl), "got {result:?}");
}

#[rstest]
#[tokio::test]
async fn update_migration_metadata_without_lock_expect_lock_expired(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let result =
        metadata::common::update_migration_metadata(&session, &ks, METADATA_KEYSPACE, uuid::Uuid::new_v4()).await;

    // Then
    assert!(matches!(result, Err(MigrationError::LockExpired)), "got {result:?}");
}

#[rstest]
#[tokio::test]
async fn migrate_with_local_quorum_metadata_consistency_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await.with_metadata_consistency(MetadataConsistency::LocalQuorum);
    let ks = new_keyspace(&session).await;

    // When
    migrate(&session, &ks, 30, METADATA_KEYSPACE, fixture_migrations_many::migrate_all)
        .await
        .expect("migrate failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 3);
}
