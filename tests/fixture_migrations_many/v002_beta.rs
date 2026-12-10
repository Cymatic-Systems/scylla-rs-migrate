use scylla_rs_migrate::{execute_statements, MigrationError, Session};

pub async fn up(session: &Session) -> Result<(), MigrationError> {
    execute_statements(session, "CREATE TABLE IF NOT EXISTS beta (id uuid PRIMARY KEY)").await
}

pub async fn down(session: &Session) -> Result<(), MigrationError> {
    execute_statements(session, "DROP TABLE IF EXISTS beta").await
}
