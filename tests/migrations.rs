mod helpers;

use helpers::{bare_session, prepared_session};
use rstest::rstest;
use scylla_rs_migrate::{check_missing_migrations, metadata, run_migration, MigrationError, Session, METADATA_KEYSPACE};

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
    Err(MigrationError::SchemaMismatch)
}

async fn down_fail(_session: &Session) -> Result<(), MigrationError> {
    Err(MigrationError::InvalidMigrationData)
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
async fn migrate_runs_pending_migrations_expect_ok(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;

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
async fn migrate_skips_already_recorded_expect_ok(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;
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
    #[future(awt)] prepared_session: (Session, String),
) {
    // Given: migration applied with original source
    let (session, ks) = prepared_session;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_v1")
        .await
        .expect("first run failed");

    // When: re-run with different source (simulates editing an applied migration file)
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
    #[future(awt)] prepared_session: (Session, String),
) {
    // Given: "mig_a" is applied, but the binary only declares "mig_b"
    let (session, ks) = prepared_session;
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
    #[future(awt)] prepared_session: (Session, String),
) {
    // Given
    let (session, ks) = prepared_session;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_mig_a")
        .await
        .expect("setup failed");

    // When / Then: known_tags includes every applied migration
    check_missing_migrations(&session, &ks, METADATA_KEYSPACE, &["mig_a", "mig_b"])
        .await
        .expect("should not error when all applied migrations are known");
}

#[rstest]
#[tokio::test]
async fn migrate_records_failed_state_when_down_also_fails(
    #[future(awt)] prepared_session: (Session, String),
) {
    // Given
    let (session, ks) = prepared_session;

    // When: up fails, down also fails — should record FAILED
    let result = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_double_fail_2", up_fail, down_fail, "source_double_fail_2").await;
    assert!(result.is_err(), "expected error when both up and down fail");

    // Then: subsequent run returns PreviouslyFailedMigration instead of retrying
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
    #[future(awt)] prepared_session: (Session, String),
) {
    // Given
    let (session, ks) = prepared_session;

    // When: up fails but down succeeds — should NOT record anything
    let _ = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail_recover", up_fail, down_a, "source_fail_recover").await;

    // Then: migration is not in the metadata table, so it retries normally
    let result2 = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail_recover", up_fail, down_a, "source_fail_recover").await;
    assert!(
        !matches!(result2, Err(MigrationError::PreviouslyFailedMigration(_))),
        "should not be PreviouslyFailedMigration when rollback succeeded"
    );
}

#[rstest]
#[tokio::test]
async fn migrate_errors_on_out_of_order_expect_out_of_order(
    #[future(awt)] prepared_session: (Session, String),
) {
    // Given: "z_mig" is applied first (sorts last lexicographically)
    let (session, ks) = prepared_session;
    run_migration(&session, &ks, METADATA_KEYSPACE, "z_mig", up_b, down_b, "source_z_mig")
        .await
        .expect("z_mig setup failed");

    // When: attempt to run "a_mig" which sorts before "z_mig"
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
async fn migrate_rollback_on_failure_expect_error(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;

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
async fn migrate_rollback_down_also_fails_expect_error(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;

    // When
    let result = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_double_fail", up_fail, down_fail, "source_mig_double_fail").await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::InvalidMigrationData)),
        "expected down's error to be propagated, got {:?}",
        result
    );
}

#[rstest]
#[tokio::test]
async fn execute_statements_with_invalid_cql_expect_error(#[future(awt)] bare_session: Session) {
    // Given
    let session = bare_session;

    // When
    let result = scylla_rs_migrate::execute_statements(&session, "THIS IS NOT VALID CQL").await;

    // Then
    assert!(
        matches!(result, Err(MigrationError::QueryError(_))),
        "expected QueryError for invalid CQL, got {:?}",
        result
    );
}
