mod helpers;

use helpers::{prepared_session_for, bare_session_for, fresh_keyspace, Backend};
use rstest::rstest;
use scylla_rs_migrate::metadata::METADATA_KEYSPACE;

#[rstest]
#[tokio::test]
async fn setup_creates_metadata_keyspace_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, _ks) = prepared_session_for(backend).await;

    // When
    let row = session
        .query_unpaged(
            format!("SELECT keyspace_name FROM system_schema.keyspaces WHERE keyspace_name = '{METADATA_KEYSPACE}'"),
            &[],
        )
        .await
        .expect("query failed")
        .into_rows_result()
        .expect("expected rows result")
        .maybe_first_row::<(String,)>()
        .expect("failed to get row");

    // Then
    assert!(row.is_some(), "metadata keyspace not found");
}

#[rstest]
#[tokio::test]
async fn setup_creates_user_keyspace_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, ks) = prepared_session_for(backend).await;

    // When
    let row = session
        .query_unpaged(
            format!("SELECT keyspace_name FROM system_schema.keyspaces WHERE keyspace_name = '{ks}'"),
            &[],
        )
        .await
        .expect("query failed")
        .into_rows_result()
        .expect("expected rows result")
        .maybe_first_row::<(String,)>()
        .expect("failed to get row");

    // Then
    assert!(row.is_some(), "user keyspace '{ks}' not found");
}

#[rstest]
#[tokio::test]
async fn setup_creates_tracking_tables_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, _ks) = prepared_session_for(backend).await;

    // When / Then
    for table in &["migrations", "migrations_metadata"] {
        session
            .query_unpaged(
                format!("SELECT table_name FROM system_schema.tables WHERE keyspace_name = '{METADATA_KEYSPACE}' AND table_name = '{table}'"),
                &[],
            )
            .await
            .expect("query failed")
            .into_rows_result()
            .expect("expected rows result")
            .maybe_first_row::<(String,)>()
            .expect("failed to get row")
            .unwrap_or_else(|| panic!("{table} table not found"));
    }
}

#[rstest]
#[tokio::test]
async fn setup_is_idempotent_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await;
    let ks = fresh_keyspace();

    // When
    scylla_rs_migrate::metadata::setup::execute(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("first setup failed");

    // Then
    scylla_rs_migrate::metadata::setup::execute(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("second setup should not error");
}
