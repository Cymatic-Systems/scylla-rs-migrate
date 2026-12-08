mod helpers;

use helpers::{bare_session, fresh_keyspace, prepared_session};
use rstest::rstest;
use scylla_rs_migrate::metadata::METADATA_KEYSPACE;
use scylla_rs_migrate::Session;

#[rstest]
#[tokio::test]
async fn setup_creates_metadata_keyspace_expect_ok(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, _ks) = prepared_session;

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
async fn setup_creates_user_keyspace_expect_ok(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, ks) = prepared_session;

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
async fn setup_creates_tracking_tables_expect_ok(#[future(awt)] prepared_session: (Session, String)) {
    // Given
    let (session, _ks) = prepared_session;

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
async fn setup_is_idempotent_expect_ok(#[future(awt)] bare_session: Session, fresh_keyspace: String) {
    // Given
    let session = bare_session;

    // When
    scylla_rs_migrate::metadata::setup::execute(&session, &fresh_keyspace, METADATA_KEYSPACE)
        .await
        .expect("first setup failed");

    // Then
    scylla_rs_migrate::metadata::setup::execute(&session, &fresh_keyspace, METADATA_KEYSPACE)
        .await
        .expect("second setup should not error");
}
