mod helpers;

use helpers::{bare_session_for, fresh_keyspace, new_keyspace, prepared_session_for, Backend};
use scylla_rs_migrate::MigrationError;
use std::collections::HashMap;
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
async fn setup_without_application_keyspace_expect_keyspace_not_found(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await;
    let ks = fresh_keyspace();

    // When
    let result = scylla_rs_migrate::metadata::setup::execute(&session, &ks, METADATA_KEYSPACE).await;

    // Then
    assert!(matches!(&result, Err(MigrationError::KeyspaceNotFound(name)) if *name == ks), "got {result:?}");
}

async fn replication_of(session: &scylla_rs_migrate::Session, ks: &str) -> HashMap<String, String> {
    session
        .query_unpaged(
            format!("SELECT replication FROM system_schema.keyspaces WHERE keyspace_name = '{ks}'"),
            &[],
        )
        .await
        .expect("query failed")
        .into_rows_result()
        .expect("expected rows result")
        .first_row::<(HashMap<String, String>,)>()
        .expect("keyspace not found")
        .0
}

#[rstest]
#[tokio::test]
async fn setup_creates_metadata_keyspace_with_application_replication_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await;
    let ks = fresh_keyspace();
    let metadata_ks = format!("{ks}_meta");
    session
        .query_unpaged(
            format!("CREATE KEYSPACE {ks} WITH replication = {{'class': 'NetworkTopologyStrategy', 'datacenter1': 1}}"),
            &[],
        )
        .await
        .expect("keyspace creation failed");

    // When
    scylla_rs_migrate::metadata::setup::execute(&session, &ks, &metadata_ks)
        .await
        .expect("setup failed");

    // Then
    assert_eq!(replication_of(&session, &metadata_ks).await, replication_of(&session, &ks).await);
}

#[rstest]
#[tokio::test]
async fn setup_keeps_existing_metadata_keyspace_replication_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await;
    let ks = new_keyspace(&session).await;
    let metadata_ks = format!("{ks}_meta");
    let tablets = if backend == Backend::ScyllaDB { " AND tablets = {'enabled': false}" } else { "" };
    session
        .query_unpaged(
            format!("CREATE KEYSPACE {metadata_ks} WITH replication = {{'class': 'NetworkTopologyStrategy', 'datacenter1': 1}}{tablets}"),
            &[],
        )
        .await
        .expect("keyspace creation failed");
    let before = replication_of(&session, &metadata_ks).await;

    // When
    scylla_rs_migrate::metadata::setup::execute(&session, &ks, &metadata_ks)
        .await
        .expect("setup failed");

    // Then
    assert_eq!(replication_of(&session, &metadata_ks).await, before);
}

#[rstest]
#[tokio::test]
async fn setup_creates_tracking_tables_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let (session, _ks) = prepared_session_for(backend).await;

    // When
    let rows = session
        .query_unpaged(
            format!("SELECT table_name FROM system_schema.tables WHERE keyspace_name = '{METADATA_KEYSPACE}'"),
            &[],
        )
        .await
        .expect("query failed")
        .into_rows_result()
        .expect("expected rows result");
    let tables: Vec<String> = rows
        .rows::<(String,)>()
        .expect("failed to read rows")
        .map(|row| row.expect("failed to deserialize row").0)
        .collect();

    // Then
    for table in ["migrations", "migrations_metadata", "library_version"] {
        assert!(tables.iter().any(|t| t == table), "{table} table not found in {tables:?}");
    }
}

#[rstest]
#[tokio::test]
async fn setup_is_idempotent_expect_ok(
    #[values(Backend::ScyllaDB, Backend::Cassandra)] backend: Backend,
) {
    // Given
    let session = bare_session_for(backend).await;
    let ks = new_keyspace(&session).await;

    // When
    scylla_rs_migrate::metadata::setup::execute(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("first setup failed");

    // Then
    scylla_rs_migrate::metadata::setup::execute(&session, &ks, METADATA_KEYSPACE)
        .await
        .expect("second setup should not error");
}
