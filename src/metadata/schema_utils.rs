use crate::metadata::migration_errors::MigrationError;
use crate::scylla_session_wrapper::Session;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// Deterministic snapshot of the structure of a keyspace, built from `system_schema`.
///
/// Only structural schema is captured: what each object is made of, not how it is tuned.
/// Keyspace replication and table options (compaction, caching, TTL defaults and so on) are
/// left out, so operational changes and database upgrades that render those options
/// differently do not count as schema changes.
#[derive(Serialize)]
pub struct DeterministicDbSchemaData {
    pub tables: BTreeMap<String, TableEntry>,
    pub views: BTreeMap<String, ViewEntry>,
    pub user_defined_types: BTreeMap<String, Vec<FieldEntry>>,
    pub indexes: BTreeMap<String, BTreeMap<String, IndexEntry>>,
    pub functions: BTreeMap<String, FunctionEntry>,
    pub aggregates: BTreeMap<String, AggregateEntry>,
}

/// A base table's column definitions.
#[derive(Serialize)]
pub struct TableEntry {
    pub columns: BTreeMap<String, ColumnEntry>,
}

/// A column's definition as stored in `system_schema.columns`.
#[derive(Serialize, PartialOrd, Ord, PartialEq, Eq)]
pub struct ColumnEntry {
    pub kind: String,             // partition_key | clustering | regular | static
    pub position: i32,            // key position, or -1 for non-key columns
    pub cql_type: String,         // e.g. "uuid", "text", "list<int>", "frozen<mytype>"
    pub clustering_order: String, // ASC | DESC | NONE
}

/// A materialized view's definition.
#[derive(Serialize)]
pub struct ViewEntry {
    pub base_table_name: String,
    pub where_clause: String,
    pub columns: BTreeMap<String, ColumnEntry>,
}

/// A single field in a user-defined type.
///
/// Fields are kept in definition order (as stored in `system_schema.types`)
/// because UDT field positions are semantically significant.
#[derive(Serialize, PartialOrd, Ord, PartialEq, Eq)]
pub struct FieldEntry {
    pub name: String,
    pub cql_type: String,
}

/// A secondary index definition from `system_schema.indexes`.
#[derive(Serialize)]
pub struct IndexEntry {
    pub kind: String,
    pub options: BTreeMap<String, String>,
}

/// A user-defined function from `system_schema.functions`.
#[derive(Serialize)]
pub struct FunctionEntry {
    pub argument_names: Vec<String>,
    pub body: String,
    pub called_on_null_input: bool,
    pub language: String,
    pub return_type: String,
}

/// A user-defined aggregate from `system_schema.aggregates`.
#[derive(Serialize)]
pub struct AggregateEntry {
    pub argument_types: Vec<String>,
    pub final_func: Option<String>,
    pub initcond: Option<String>,
    pub return_type: String,
    pub state_func: String,
    pub state_type: String,
}

/// Returns `true` if `keyspace` contains at least one base table.
///
/// Used to detect whether a keyspace was migrated under a different metadata keyspace, a
/// configuration mistake that would cause `run_migration` to replay already-applied
/// migrations and potentially corrupt the schema via their `down` functions.
///
/// # Errors
///
/// Returns `Err` if the `system_schema.tables` query fails.
pub async fn keyspace_has_tables(session: &Session, keyspace: &str) -> Result<bool, MigrationError> {
    let prepared = session
        .prepare("SELECT table_name FROM system_schema.tables WHERE keyspace_name = ? LIMIT 1")
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let has = result.into_rows_result()?.rows::<(String,)>()?.next().is_some();
    Ok(has)
}

/// Returns the replication options of `keyspace`, as stored in `system_schema.keyspaces`.
///
/// # Errors
///
/// Returns `Err(KeyspaceNotFound)` if the keyspace does not exist, or `Err` if the query fails.
pub async fn query_keyspace_replication(
    session: &Session,
    keyspace: &str,
) -> Result<BTreeMap<String, String>, MigrationError> {
    let prepared = session
        .prepare("SELECT replication FROM system_schema.keyspaces WHERE keyspace_name = ?")
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let (replication,) = result
        .into_rows_result()?
        .maybe_first_row::<(HashMap<String, String>,)>()?
        .ok_or_else(|| MigrationError::KeyspaceNotFound(keyspace.to_owned()))?;
    Ok(replication.into_iter().collect())
}

/// Queries `system_schema` and returns a deterministic schema snapshot for `keyspace`.
///
/// # Errors
///
/// Returns `Err(KeyspaceNotFound)` if the keyspace does not exist, or `Err` if any
/// `system_schema` query fails or rows cannot be deserialised.
pub async fn query_schema_data(session: &Session, keyspace: &str) -> Result<DeterministicDbSchemaData, MigrationError> {
    query_keyspace_replication(session, keyspace).await?;
    let view_metadata = query_view_metadata(session, keyspace).await?;
    let all_columns = query_all_columns(session, keyspace).await?;
    let user_defined_types = query_types(session, keyspace).await?;
    let all_indexes = query_indexes(session, keyspace).await?;
    let functions = query_functions(session, keyspace).await?;
    let aggregates = query_aggregates(session, keyspace).await?;

    let mut table_columns: BTreeMap<String, BTreeMap<String, ColumnEntry>> = BTreeMap::new();
    let mut view_columns: BTreeMap<String, BTreeMap<String, ColumnEntry>> = BTreeMap::new();
    for (table_name, col_name, entry) in all_columns {
        let target = if view_metadata.contains_key(&table_name) { &mut view_columns } else { &mut table_columns };
        target.entry(table_name).or_default().insert(col_name, entry);
    }

    let tables = table_columns
        .into_iter()
        .map(|(name, columns)| (name, TableEntry { columns }))
        .collect();

    let views = view_metadata
        .into_iter()
        .map(|(view_name, (base_table_name, where_clause))| {
            let columns = view_columns.remove(&view_name).unwrap_or_default();
            (view_name, ViewEntry { base_table_name, where_clause, columns })
        })
        .collect();

    let mut indexes: BTreeMap<String, BTreeMap<String, IndexEntry>> = BTreeMap::new();
    for (table_name, index_name, entry) in all_indexes {
        indexes.entry(table_name).or_default().insert(index_name, entry);
    }

    Ok(DeterministicDbSchemaData { tables, views, user_defined_types, indexes, functions, aggregates })
}

/// Lists the differences between two serialized schema snapshots, as human-readable
/// entries such as `added tables.users.columns.email`.
///
/// Objects are compared key by key; any other value (including arrays such as UDT fields)
/// is compared as a whole. Returns a single entry if either snapshot is not valid JSON.
pub(crate) fn diff_snapshots(stored: &str, current: &str) -> Vec<String> {
    match (serde_json::from_str::<Value>(stored), serde_json::from_str::<Value>(current)) {
        (Ok(stored), Ok(current)) => {
            let mut differences = Vec::new();
            diff_values("", &stored, &current, &mut differences);
            differences
        }
        _ => vec!["stored snapshot could not be read".to_owned()],
    }
}

fn diff_values(path: &str, stored: &Value, current: &Value, out: &mut Vec<String>) {
    match (stored, current) {
        (Value::Object(old), Value::Object(new)) => {
            let child = |key: &str| if path.is_empty() { key.to_owned() } else { format!("{path}.{key}") };
            for (key, old_value) in old {
                match new.get(key) {
                    Some(new_value) => diff_values(&child(key), old_value, new_value, out),
                    None => out.push(format!("removed {}", child(key))),
                }
            }
            for key in new.keys().filter(|key| !old.contains_key(*key)) {
                out.push(format!("added {}", child(key)));
            }
        }
        (old, new) if old != new => out.push(format!("changed {path}")),
        _ => {}
    }
}

async fn query_view_metadata(
    session: &Session,
    keyspace: &str,
) -> Result<BTreeMap<String, (String, String)>, MigrationError> {
    let prepared = session
        .prepare(
            "SELECT view_name, base_table_name, where_clause \
             FROM system_schema.views WHERE keyspace_name = ?",
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut views: BTreeMap<String, (String, String)> = BTreeMap::new();
    for row in result.into_rows_result()?.rows::<(String, String, String)>()? {
        let (view_name, base_table_name, where_clause) = row?;
        views.insert(view_name, (base_table_name, where_clause));
    }
    Ok(views)
}

async fn query_all_columns(
    session: &Session,
    keyspace: &str,
) -> Result<Vec<(String, String, ColumnEntry)>, MigrationError> {
    // "type" is a CQL reserved word and must be double-quoted as an identifier.
    let prepared = session
        .prepare(
            r#"SELECT table_name, column_name, kind, position, "type", clustering_order
               FROM system_schema.columns WHERE keyspace_name = ?"#,
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut columns = Vec::new();
    for row in result.into_rows_result()?.rows::<(String, String, String, i32, String, String)>()? {
        let (table_name, column_name, kind, position, cql_type, clustering_order) = row?;
        columns.push((table_name, column_name, ColumnEntry { kind, position, cql_type, clustering_order }));
    }
    Ok(columns)
}

async fn query_types(session: &Session, keyspace: &str) -> Result<BTreeMap<String, Vec<FieldEntry>>, MigrationError> {
    let prepared = session
        .prepare(
            "SELECT type_name, field_names, field_types \
             FROM system_schema.types WHERE keyspace_name = ?",
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut types: BTreeMap<String, Vec<FieldEntry>> = BTreeMap::new();
    for row in result.into_rows_result()?.rows::<(String, Vec<String>, Vec<String>)>()? {
        let (type_name, field_names, field_types) = row?;
        let fields = field_names
            .into_iter()
            .zip(field_types)
            .map(|(name, cql_type)| FieldEntry { name, cql_type })
            .collect();
        types.insert(type_name, fields);
    }
    Ok(types)
}

async fn query_indexes(session: &Session, keyspace: &str) -> Result<Vec<(String, String, IndexEntry)>, MigrationError> {
    let prepared = session
        .prepare(
            "SELECT table_name, index_name, kind, options \
             FROM system_schema.indexes WHERE keyspace_name = ?",
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut indexes = Vec::new();
    for row in result
        .into_rows_result()?
        .rows::<(String, String, String, HashMap<String, String>)>()?
    {
        let (table_name, index_name, kind, options) = row?;
        indexes.push((table_name, index_name, IndexEntry { kind, options: options.into_iter().collect() }));
    }
    Ok(indexes)
}

async fn query_functions(session: &Session, keyspace: &str) -> Result<BTreeMap<String, FunctionEntry>, MigrationError> {
    type Row = (String, Vec<String>, Vec<String>, String, bool, String, String);
    let prepared = session
        .prepare(
            "SELECT function_name, argument_types, argument_names, body, \
             called_on_null_input, language, return_type \
             FROM system_schema.functions WHERE keyspace_name = ?",
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut functions: BTreeMap<String, FunctionEntry> = BTreeMap::new();
    for row in result.into_rows_result()?.rows::<Row>()? {
        let (function_name, argument_types, argument_names, body, called_on_null_input, language, return_type) = row?;
        // Functions can be overloaded, so the key includes argument types.
        let key = format!("{}({})", function_name, argument_types.join(","));
        functions.insert(key, FunctionEntry { argument_names, body, called_on_null_input, language, return_type });
    }
    Ok(functions)
}

async fn query_aggregates(
    session: &Session,
    keyspace: &str,
) -> Result<BTreeMap<String, AggregateEntry>, MigrationError> {
    type Row = (String, Vec<String>, Option<String>, Option<String>, String, String, String);
    let prepared = session
        .prepare(
            "SELECT aggregate_name, argument_types, final_func, initcond, \
             return_type, state_func, state_type \
             FROM system_schema.aggregates WHERE keyspace_name = ?",
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut aggregates: BTreeMap<String, AggregateEntry> = BTreeMap::new();
    for row in result.into_rows_result()?.rows::<Row>()? {
        let (aggregate_name, argument_types, final_func, initcond, return_type, state_func, state_type) = row?;
        let key = format!("{}({})", aggregate_name, argument_types.join(","));
        aggregates.insert(
            key,
            AggregateEntry { argument_types, final_func, initcond, return_type, state_func, state_type },
        );
    }
    Ok(aggregates)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(cql_type: &str) -> ColumnEntry {
        ColumnEntry {
            kind: "regular".to_owned(),
            position: -1,
            cql_type: cql_type.to_owned(),
            clustering_order: "NONE".to_owned(),
        }
    }

    fn schema_with_table(table_name: &str, columns: &[(&str, &str)]) -> DeterministicDbSchemaData {
        let columns = columns.iter().map(|(name, ty)| ((*name).to_owned(), column(ty))).collect();
        DeterministicDbSchemaData {
            tables: BTreeMap::from([(table_name.to_owned(), TableEntry { columns })]),
            views: BTreeMap::new(),
            user_defined_types: BTreeMap::new(),
            indexes: BTreeMap::new(),
            functions: BTreeMap::new(),
            aggregates: BTreeMap::new(),
        }
    }

    fn json(schema: &DeterministicDbSchemaData) -> String {
        serde_json::to_string(schema).expect("schema serializes")
    }

    #[test]
    fn identical_schemas_serialize_identically() {
        // Given
        let a = schema_with_table("users", &[("id", "uuid")]);
        let b = schema_with_table("users", &[("id", "uuid")]);

        // When
        let (json_a, json_b) = (json(&a), json(&b));

        // Then
        assert_eq!(json_a, json_b);
    }

    #[test]
    fn different_schemas_serialize_differently() {
        // Given
        let a = schema_with_table("users", &[("id", "uuid")]);
        let b = schema_with_table("accounts", &[("id", "uuid")]);

        // When
        let (json_a, json_b) = (json(&a), json(&b));

        // Then
        assert_ne!(json_a, json_b);
    }

    #[test]
    fn diff_of_identical_snapshots_is_empty() {
        // Given
        let snapshot = json(&schema_with_table("users", &[("id", "uuid")]));

        // When
        let differences = diff_snapshots(&snapshot, &snapshot);

        // Then
        assert!(differences.is_empty());
    }

    #[test]
    fn diff_reports_added_removed_and_changed_objects() {
        // Given
        let stored = json(&schema_with_table("users", &[("id", "uuid"), ("name", "text"), ("age", "int")]));
        let current = json(&schema_with_table("users", &[("id", "uuid"), ("name", "varchar"), ("email", "text")]));

        // When
        let differences = diff_snapshots(&stored, &current);

        // Then
        assert_eq!(
            differences,
            [
                "removed tables.users.columns.age",
                "changed tables.users.columns.name.cql_type",
                "added tables.users.columns.email",
            ]
        );
    }

    #[test]
    fn diff_reports_whole_tables_once() {
        // Given
        let stored = json(&schema_with_table("users", &[("id", "uuid")]));
        let current = json(&schema_with_table("accounts", &[("id", "uuid")]));

        // When
        let differences = diff_snapshots(&stored, &current);

        // Then
        assert_eq!(differences, ["removed tables.users", "added tables.accounts"]);
    }

    #[test]
    fn diff_of_unreadable_snapshot_reports_it() {
        // Given
        let current = json(&schema_with_table("users", &[("id", "uuid")]));

        // When
        let differences = diff_snapshots("not json", &current);

        // Then
        assert_eq!(differences, ["stored snapshot could not be read"]);
    }
}
