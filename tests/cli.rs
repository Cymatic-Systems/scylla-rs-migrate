mod fixture_migrations_many;
mod helpers;

use helpers::{bare_session_for, new_keyspace, prepared_session_for, uri_for, Backend};
use rstest::rstest;
use scylla_rs_migrate::{cli, execute_statements, metadata, run_migration, MetadataConsistency, MigrationError, Session, METADATA_KEYSPACE};

async fn up_a(session: &Session) -> Result<(), MigrationError> {
    execute_statements(session, "CREATE TABLE IF NOT EXISTS cli_table_a (id uuid PRIMARY KEY)").await
}

async fn down_a(session: &Session) -> Result<(), MigrationError> {
    execute_statements(session, "DROP TABLE IF EXISTS cli_table_a").await
}

async fn up_fail(_session: &Session) -> Result<(), MigrationError> {
    Err(MigrationError::InvalidMigrationData("up failed".to_owned()))
}

async fn down_fail(_session: &Session) -> Result<(), MigrationError> {
    Err(MigrationError::InvalidMigrationData("down failed".to_owned()))
}

// cli::baseline

#[rstest]
#[tokio::test]
async fn baseline_records_unapplied_migrations_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let report = cli::baseline(&session, &ks, METADATA_KEYSPACE, &[("mig_a", "source_a"), ("mig_b", "source_b")])
        .await
        .expect("baseline failed");

    // Then
    assert_eq!(report.baselined, 2);
    assert_eq!(report.skipped, 0);
    let done = metadata::common::get_executed_migrations(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch migrations");
    assert!(done.contains("mig_a"));
    assert!(done.contains("mig_b"));
}

#[rstest]
#[tokio::test]
async fn baseline_skips_already_applied_migrations_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_a")
        .await
        .expect("setup migration failed");

    // When
    let report = cli::baseline(&session, &ks, METADATA_KEYSPACE, &[("mig_a", "source_a")])
        .await
        .expect("baseline failed");

    // Then
    assert_eq!(report.baselined, 0);
    assert_eq!(report.skipped, 1);
}

#[rstest]
#[tokio::test]
async fn baseline_already_failed_migration_expect_previously_failed_migration(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let _ = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail", up_fail, down_fail, "source_fail").await;

    // When
    let result = cli::baseline(&session, &ks, METADATA_KEYSPACE, &[("mig_fail", "source_fail")]).await;

    // Then
    assert!(matches!(result, Err(MigrationError::PreviouslyFailedMigration(ref tag)) if tag == "mig_fail"));
}

#[rstest]
#[tokio::test]
async fn baseline_empty_list_is_noop_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let report = cli::baseline(&session, &ks, METADATA_KEYSPACE, &[])
        .await
        .expect("baseline failed");

    // Then
    assert_eq!(report.baselined, 0);
    assert_eq!(report.skipped, 0);
}

// cli::status

#[rstest]
#[tokio::test]
async fn status_returns_applied_migrations_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_a")
        .await
        .expect("migration failed");

    // When
    let report = cli::status(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("status failed");

    // Then
    assert_eq!(report.applied_count, 1);
    assert_eq!(report.failed_count, 0);
    assert!(report.records.iter().any(|r| r.name == "mig_a" && r.status == "APPLIED" && r.applied_at.is_some()));
}

#[rstest]
#[tokio::test]
async fn status_with_invalid_keyspace_name_expect_invalid_keyspace_name(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, _ks) = prepared_session_for(backend).await;

    // When
    let result = cli::status(&session, "Marketplace", METADATA_KEYSPACE).await;

    // Then
    assert!(matches!(result, Err(MigrationError::InvalidKeyspaceName(ref name)) if name == "Marketplace"));
}

#[rstest]
#[tokio::test]
async fn status_returns_failed_migrations_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    let _ = run_migration(&session, &ks, METADATA_KEYSPACE, "mig_fail", up_fail, down_fail, "source_fail").await;

    // When
    let report = cli::status(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("status failed");

    // Then
    assert_eq!(report.failed_count, 1);
    assert_eq!(report.applied_count, 0);
    assert!(report.records.iter().any(|r| r.name == "mig_fail" && r.status == "FAILED"));
}

#[rstest]
#[tokio::test]
async fn status_empty_keyspace_returns_empty_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let report = cli::status(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("status failed");

    // Then
    assert_eq!(report.applied_count, 0);
    assert_eq!(report.failed_count, 0);
    assert!(report.records.is_empty());
}

#[rstest]
#[tokio::test]
async fn status_mixed_applied_and_failed_returns_correct_counts_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_a")
        .await
        .expect("mig_a failed");
    // z_fail sorts after mig_a so the out-of-order check passes; both up and down fail → FAILED record
    let _ = run_migration(&session, &ks, METADATA_KEYSPACE, "z_fail", up_fail, down_fail, "source_fail").await;

    // When
    let report = cli::status(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("status failed");

    // Then
    assert_eq!(report.applied_count, 1);
    assert_eq!(report.failed_count, 1);
}

// cli::revalidate_all

#[rstest]
#[tokio::test]
async fn revalidate_all_revalidates_applied_skips_unapplied_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_v1")
        .await
        .expect("migration failed");

    // When
    let report = cli::revalidate_all(
        &session, &ks, METADATA_KEYSPACE,
        &[("mig_a", "source_v2"), ("mig_b", "source_b")],
    )
    .await
    .expect("revalidate_all failed");

    // Then
    assert_eq!(report.revalidated, 1);
    assert_eq!(report.skipped, 1);
    run_migration(&session, &ks, METADATA_KEYSPACE, "mig_a", up_a, down_a, "source_v2")
        .await
        .expect("checksum should have been updated to match source_v2");
}

#[rstest]
#[tokio::test]
async fn revalidate_all_empty_list_is_noop_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let report = cli::revalidate_all(&session, &ks, METADATA_KEYSPACE, &[])
        .await
        .expect("revalidate_all failed");

    // Then
    assert_eq!(report.revalidated, 0);
    assert_eq!(report.skipped, 0);
}

// cli::run / cli::run_partial / cli::rollback with macro-generated functions

async fn config_for(backend: Backend) -> cli::Config {
    cli::Config {
        uri: uri_for(backend).await,
        keyspace: new_keyspace(&bare_session_for(backend).await).await,
        user: None,
        password: None,
        lock_timeout_secs: 30,
        metadata_keyspace: METADATA_KEYSPACE.to_owned(),
        metadata_consistency: MetadataConsistency::Quorum,
    }
}

async fn applied(backend: Backend, keyspace: &str) -> Vec<String> {
    let session = bare_session_for(backend).await;
    let mut done: Vec<String> = metadata::common::get_executed_migrations(&session, keyspace, METADATA_KEYSPACE)
        .await
        .expect("failed to fetch executed migrations")
        .into_iter()
        .collect();
    done.sort();
    done
}

#[rstest]
#[tokio::test]
async fn cli_run_partial_and_rollback_accept_generated_functions_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let config = config_for(backend).await;

    // When
    cli::run_partial(config.clone(), 1, fixture_migrations_many::migrate_up)
        .await
        .expect("run_partial failed");
    let after_partial = applied(backend, &config.keyspace).await;
    cli::run(config.clone(), fixture_migrations_many::migrate_all)
        .await
        .expect("run failed");
    let after_run = applied(backend, &config.keyspace).await;
    cli::rollback(config.clone(), 2, fixture_migrations_many::migrate_down)
        .await
        .expect("rollback failed");
    let after_rollback = applied(backend, &config.keyspace).await;

    // Then
    assert_eq!(after_partial, ["v001_alpha"]);
    assert_eq!(after_run, ["v001_alpha", "v002_beta", "v003_gamma"]);
    assert_eq!(after_rollback, ["v001_alpha"]);
}
