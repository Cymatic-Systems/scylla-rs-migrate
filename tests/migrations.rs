mod helpers;

use helpers::{bare_session_for, prepared_session_for, Backend};
use rstest::rstest;
use scylla_rs_migrate::{baseline_failed_migration, baseline_migration, check_missing_migrations, compute_checksum, metadata, revalidate_migration, rollback_migration, run_migration, MigrationError, Session, METADATA_KEYSPACE};

async fn up_a(session: &Session) -> Result<(), MigrationError> {
    scylla_rs_migrate::execute_statements(
        session,
        "CREATE TABLE IF NOT EXISTS test_table_a (id uuid PRIMARY KEY)",
    )
    .await
}

async fn down_a(session: &Session) -> Result<(), MigrationError> {
    scylla_rs_migrate::execute_statements(session, "DROP TABLE IF EXISTS test_table_a").await
}

async fn up_b(session: &Session) -> Result<(), MigrationError> {
    scylla_rs_migrate::execute_statements(
        session,
        "CREATE TABLE IF NOT EXISTS test_table_b (id uuid PRIMARY KEY)",
    )
    .await
}

async fn down_b(session: &Session) -> Result<(), MigrationError> {
    scylla_rs_migrate::execute_statements(session, "DROP TABLE IF EXISTS test_table_b").await
}

async fn up_fail(_session: &Session) -> Result<(), MigrationError> {
    Err(MigrationError::InvalidMigrationData("up failed".to_owned()))
}

async fn down_fail(_session: &Session) -> Result<(), MigrationError> {
    Err(MigrationError::InvalidMigrationData("down failed".to_owned()))
}

async fn down_fail_tracker(session: &Session) -> Result<(), MigrationError> {
    scylla_rs_migrate::execute_statements(
        session,
        "CREATE TABLE IF NOT EXISTS rollback_sentinel (id uuid PRIMARY KEY)",
    )
    .await
}

#[rstest]
#[tokio::test]
async fn migrate_runs_pending_migrations_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_mig_a")
        .await
        .expect("migration a failed");
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_b", up_b, down_b, "source_mig_b")
        .await
        .expect("migration b failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(done.contains("mig_a"));
    assert!(done.contains("mig_b"));
}

#[rstest]
#[tokio::test]
async fn migrate_skips_already_recorded_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_mig_a")
        .await
        .expect("first run failed");

    // When
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_mig_a")
        .await
        .expect("second run should be a no-op");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 1, "migration should not be recorded twice");
}

#[rstest]
#[tokio::test]
async fn migrate_errors_on_checksum_mismatch_expect_checksum_mismatch(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_v1")
        .await
        .expect("first run failed");

    // When
    let result = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_v2").await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::ChecksumMismatch(_))),
        "expected ChecksumMismatch, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn migrate_errors_on_missing_migration_expect_missing_migration(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_mig_a")
        .await
        .expect("setup failed");

    // When
    let result = check_missing_migrations(&session, &ks, METADATA_KEYSPACE, &["mig_b"]).await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::MissingMigration(_))),
        "expected MissingMigration, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn migrate_no_error_when_all_applied_migrations_are_known(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_mig_a")
        .await
        .expect("setup failed");

    // When
    let result = check_missing_migrations(&session, &ks, METADATA_KEYSPACE, &["mig_a", "mig_b"]).await;

    // Then
    result.expect("should not error when all applied migrations are known");
}

#[rstest]
#[tokio::test]
async fn migrate_records_failed_state_when_down_also_fails(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let result = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_double_fail_2", up_fail, down_fail, "source_double_fail_2").await;
    assert!(result.is_err(), "expected error when both up and down fail");

    // Then
    let result2 = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_double_fail_2", up_fail, down_fail, "source_double_fail_2").await;
    assert!(
        matches!(result2, Err(MigrationError::PreviouslyFailedMigration(_))),
        "expected PreviouslyFailedMigration on retry, got {:?}",
        result2
    );
}

#[rstest]
#[tokio::test]
async fn migrate_does_not_record_failed_state_when_down_succeeds(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let _ = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail_recover", up_fail, down_a, "source_fail_recover").await;

    // Then
    let result2 = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail_recover", up_fail, down_a, "source_fail_recover").await;
    assert!(
        !matches!(result2, Err(MigrationError::PreviouslyFailedMigration(_))),
        "should not be PreviouslyFailedMigration when rollback succeeded"
    );
}

#[rstest]
#[tokio::test]
async fn migrate_errors_on_out_of_order_expect_out_of_order(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "z_mig", up_b, down_b, "source_z_mig")
        .await
        .expect("z_mig setup failed");

    // When
    let result = run_migration(&session, &ks, METADATA_KEYSPACE, "a_mig", up_a, down_a, "source_a_mig").await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::OutOfOrder { .. })),
        "expected OutOfOrder, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn migrate_rollback_on_failure_expect_error(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let result = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail", up_fail, down_fail_tracker, "source_mig_fail").await;

    // Then
    assert!(result.is_err(), "expected migration to fail");
    session
        .query_unpaged(
            format!("SELECT table_name FROM system_schema.tables WHERE keyspace_name = '{ks}' AND table_name = 'rollback_sentinel'"),
            &[],
        )
        .await
        .expect("query failed")
        .into_rows_result()
        .expect("expected rows result")
        .maybe_first_row::<(String,)>()
        .expect("failed to get row")
        .expect("rollback_sentinel not found, down was not called");
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(!done.contains("mig_fail"));
}

#[rstest]
#[tokio::test]
async fn migrate_rollback_down_also_fails_expect_rollback_failed(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let result = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_double_fail", up_fail, down_fail, "source_mig_double_fail").await;

    // Then
    match result {
        Err(MigrationError::RollbackFailed { tag, up_error, down_error }) => {
            assert_eq!(tag, "mig_double_fail");
            assert!(matches!(*up_error, MigrationError::InvalidMigrationData(ref m) if m == "up failed"));
            assert!(matches!(*down_error, MigrationError::InvalidMigrationData(ref m) if m == "down failed"));
        }
        other => panic!("expected RollbackFailed carrying both errors, got {other:?}"),
    }
}

#[rstest]
#[tokio::test]
async fn rollback_migration_removes_record_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_mig_a")
        .await
        .expect("migration failed");
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(done.contains("mig_a"));

    // When
    rollback_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", down_a)
        .await
        .expect("rollback failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(!done.contains("mig_a"), "record should be deleted after rollback");
}

#[rstest]
#[tokio::test]
async fn rollback_migration_calls_down_function_expect_side_effects(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_mig_a")
        .await
        .expect("migration failed");

    // When
    rollback_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", down_a)
        .await
        .expect("rollback failed");

    // Then
    let result = session
        .query_unpaged(
            format!("SELECT table_name FROM system_schema.tables WHERE keyspace_name = '{ks}' AND table_name = 'test_table_a'"),
            &[],
        )
        .await
        .expect("query failed")
        .into_rows_result()
        .expect("rows result failed")
        .maybe_first_row::<(String,)>()
        .expect("failed to get row");
    assert!(result.is_none(), "test_table_a should be dropped after rollback");
}

#[rstest]
#[tokio::test]
async fn rollback_migration_error_propagates_expect_err(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_mig_a")
        .await
        .expect("migration failed");

    // When
    let result = rollback_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", down_fail).await;

    // Then
    assert!(result.is_err(), "expected error from failing down");
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(done.contains("mig_a"), "record should remain when rollback fails");
}

#[rstest]
#[tokio::test]
async fn revalidate_migration_updates_stored_checksum_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_v1")
        .await
        .expect("initial migration failed");

    // When
    revalidate_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", "source_v2")
        .await
        .expect("revalidate failed");

    // Then
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_v2")
        .await
        .expect("migration with updated checksum should not error");
}

#[rstest]
#[tokio::test]
async fn revalidate_migration_errors_when_migration_not_found_expect_not_found(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let result = revalidate_migration(&session, &ks, METADATA_KEYSPACE, "nonexistent", "source").await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::MigrationNotFound(_))),
        "expected MigrationNotFound, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn revalidate_migration_failed_migration_expect_previously_failed_migration(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let _ = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail", up_fail, down_fail, "source_mig_fail").await;

    // When
    let result = revalidate_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail", "source_v2").await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::PreviouslyFailedMigration(_))),
        "expected PreviouslyFailedMigration, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn baseline_migration_records_migration_without_running_up_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    baseline_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", "source_mig_a")
        .await
        .expect("baseline failed");

    // Then
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert!(done.contains("mig_a"), "migration should be recorded after baseline");
    let table_row = session
        .query_unpaged(
            format!("SELECT table_name FROM system_schema.tables WHERE keyspace_name = '{ks}' AND table_name = 'test_table_a'"),
            &[],
        )
        .await
        .expect("query failed")
        .into_rows_result()
        .expect("rows result failed")
        .maybe_first_row::<(String,)>()
        .expect("failed to get row");
    assert!(table_row.is_none(), "up should not have been called, test_table_a should not exist");
}

#[rstest]
#[tokio::test]
async fn baseline_migration_skips_if_already_applied_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_mig_a")
        .await
        .expect("migration failed");

    // When
    let result = baseline_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", "source_mig_a").await;

    // Then
    assert!(result.is_ok(), "baseline should return Ok when migration already applied");
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations");
    assert_eq!(done.len(), 1, "migration should not be duplicated");
}

#[rstest]
#[tokio::test]
async fn baseline_migration_errors_if_previously_failed_expect_error(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let _ = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail", up_fail, down_fail, "source_mig_fail").await;

    // When
    let result = baseline_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail", "source_mig_fail").await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::PreviouslyFailedMigration(_))),
        "expected PreviouslyFailedMigration, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn baseline_failed_migration_records_failed_migration_as_applied_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let _ = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail", up_fail, down_fail, "source_mig_fail").await;

    // When
    baseline_failed_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail", "source_mig_fail")
        .await
        .expect("baseline_failed_migration failed");

    // Then
    let state = metadata::common::fetch_migration_state(&session, &ks, METADATA_KEYSPACE, "mig_fail")
        .await
        .expect("state query failed");
    let expected = compute_checksum("source_mig_fail");
    assert!(matches!(state, Some(metadata::common::MigrationRecord::Applied { ref checksum }) if *checksum == expected));
}

#[rstest]
#[tokio::test]
async fn update_migration_checksum_overwrites_stored_checksum_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_v1")
        .await
        .expect("migration failed");

    // When
    let new_checksum = compute_checksum("source_v2");
    metadata::common::update_migration_checksum(&session, &ks, METADATA_KEYSPACE, "mig_a", &new_checksum)
        .await
        .expect("update_migration_checksum failed");

    // Then
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_v2")
        .await
        .expect("migration with updated checksum should not produce ChecksumMismatch");
}

#[rstest]
#[tokio::test]
async fn execute_statements_with_invalid_cql_expect_error(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await;

    // When
    let result = scylla_rs_migrate::execute_statements(&session, "THIS IS NOT VALID CQL").await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::QueryError(_))),
        "expected QueryError for invalid CQL, got {:?}",
        result
    );
}
