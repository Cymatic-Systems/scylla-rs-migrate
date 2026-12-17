use crate::metadata::migration_errors::MigrationError;
use crate::scylla_session_wrapper::Session;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Deterministic schema snapshot for a keyspace, built from system_schema tables.
#[derive(Serialize)]
pub struct DeterministicDbSchemaData {
    pub keyspace: KeyspaceEntry,
    pub tables: BTreeMap<String, TableEntry>,
    pub views: BTreeMap<String, ViewEntry>,
    pub user_defined_types: BTreeMap<String, Vec<FieldEntry>>,
    pub indexes: BTreeMap<String, BTreeMap<String, IndexEntry>>,
    pub functions: BTreeMap<String, FunctionEntry>,
    pub aggregates: BTreeMap<String, AggregateEntry>,
}

/// Keyspace-level settings from system_schema.keyspaces.
#[derive(Serialize)]
pub struct KeyspaceEntry {
    pub replication: BTreeMap<String, String>,
    pub durable_writes: bool,
}

/// A base table's column definitions and storage options.
#[derive(Serialize)]
pub struct TableEntry {
    pub columns: BTreeMap<String, ColumnEntry>,
    pub options: TableOptions,
}

/// Storage and performance options from system_schema.tables.
#[derive(Serialize, Default)]
pub struct TableOptions {
    pub bloom_filter_fp_chance: f64,
    pub caching: BTreeMap<String, String>,
    pub compaction: BTreeMap<String, String>,
    pub compression: BTreeMap<String, String>,
    pub default_time_to_live: i32,
    pub gc_grace_seconds: i32,
    pub speculative_retry: String,
}

/// A column's definition as stored in system_schema.columns.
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
/// Fields are kept in definition order (as stored in system_schema.types)
/// because UDT field positions are semantically significant.
#[derive(Serialize, PartialOrd, Ord, PartialEq, Eq)]
pub struct FieldEntry {
    pub name: String,
    pub cql_type: String,
}

/// A secondary index definition from system_schema.indexes.
#[derive(Serialize)]
pub struct IndexEntry {
    pub kind: String,
    pub options: BTreeMap<String, String>,
}

/// A user-defined function from system_schema.functions.
#[derive(Serialize)]
pub struct FunctionEntry {
    pub argument_names: Vec<String>,
    pub body: String,
    pub called_on_null_input: bool,
    pub language: String,
    pub return_type: String,
}

/// A user-defined aggregate from system_schema.aggregates.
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
/// Used to detect whether a keyspace was previously migrated under a different metadata
/// keyspace, a configuration mistake that would cause `run_migration` to replay already-
/// applied migrations and potentially corrupt the schema via their `down` functions.
///
/// # Errors
///
/// Returns `Err` if the `system_schema.tables` query fails.
pub async fn keyspace_has_tables(
    session: &Session,
    keyspace: &str,
) -> Result<bool, MigrationError> {
    let prepared = session
        .prepare(
            "SELECT table_name FROM system_schema.tables WHERE keyspace_name = ? LIMIT 1",
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let has = result
        .into_rows_result()?
        .rows::<(String,)>()?
        .next()
        .is_some();
    Ok(has)
}

/// Queries system_schema and returns a deterministic schema snapshot for `keyspace`.
///
/// Returns `MigrationError::KeyspaceNotFound` if the keyspace does not exist.
///
/// # Errors
///
/// Returns `Err` if any system_schema query fails or rows cannot be deserialised.
pub async fn query_schema_data(
    session: &Session,
    keyspace: &str,
) -> Result<DeterministicDbSchemaData, MigrationError> {
    let keyspace_entry = query_keyspace(session, keyspace).await?;
    let view_names = query_view_names(session, keyspace).await?;
    let view_metadata = query_view_metadata(session, keyspace).await?;
    let all_columns = query_all_columns(session, keyspace).await?;
    let mut table_options = query_table_options(session, keyspace).await?;
    let udts = query_types(session, keyspace).await?;
    let all_indexes = query_indexes(session, keyspace).await?;
    let functions = query_functions(session, keyspace).await?;
    let aggregates = query_aggregates(session, keyspace).await?;

    let mut table_columns: BTreeMap<String, BTreeMap<String, ColumnEntry>> = BTreeMap::new();
    let mut view_columns: BTreeMap<String, BTreeMap<String, ColumnEntry>> = BTreeMap::new();

    for (table_name, col_name, entry) in all_columns {
        if view_names.contains(&table_name) {
            view_columns.entry(table_name).or_default().insert(col_name, entry);
        } else {
            table_columns.entry(table_name).or_default().insert(col_name, entry);
        }
    }

    let mut tables: BTreeMap<String, TableEntry> = BTreeMap::new();
    for (table_name, columns) in table_columns {
        let options = table_options.remove(&table_name).unwrap_or_default();
        tables.insert(table_name, TableEntry { columns, options });
    }

    let mut views: BTreeMap<String, ViewEntry> = BTreeMap::new();
    for (view_name, (base_table_name, where_clause)) in view_metadata {
        let columns = view_columns.remove(&view_name).unwrap_or_default();
        views.insert(view_name, ViewEntry { base_table_name, where_clause, columns });
    }

    let mut indexes: BTreeMap<String, BTreeMap<String, IndexEntry>> = BTreeMap::new();
    for (table_name, index_name, entry) in all_indexes {
        indexes.entry(table_name).or_default().insert(index_name, entry);
    }

    Ok(DeterministicDbSchemaData {
        keyspace: keyspace_entry,
        tables,
        views,
        user_defined_types: udts,
        indexes,
        functions,
        aggregates,
    })
}

async fn query_keyspace(session: &Session, keyspace: &str) -> Result<KeyspaceEntry, MigrationError> {
    let prepared = session
        .prepare("SELECT replication, durable_writes FROM system_schema.keyspaces WHERE keyspace_name = ?")
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let row = result
        .into_rows_result()?
        .maybe_first_row::<(HashMap<String, String>, bool)>()?
        .ok_or(MigrationError::KeyspaceNotFound)?;
    let (replication, durable_writes) = row;
    Ok(KeyspaceEntry {
        replication: replication.into_iter().collect(),
        durable_writes,
    })
}

async fn query_view_names(session: &Session, keyspace: &str) -> Result<HashSet<String>, MigrationError> {
    let prepared = session
        .prepare("SELECT view_name FROM system_schema.views WHERE keyspace_name = ?")
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut names = HashSet::new();
    for row in result.into_rows_result()?.rows::<(String,)>()? {
        let (name,) = row.map_err(|_| MigrationError::InvalidMigrationData)?;
        names.insert(name);
    }
    Ok(names)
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
        let (view_name, base_table_name, where_clause) =
            row.map_err(|_| MigrationError::InvalidMigrationData)?;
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
        let (table_name, column_name, kind, position, cql_type, clustering_order) =
            row.map_err(|_| MigrationError::InvalidMigrationData)?;
        columns.push((
            table_name,
            column_name,
            ColumnEntry { kind, position, cql_type, clustering_order },
        ));
    }
    Ok(columns)
}

async fn query_table_options(
    session: &Session,
    keyspace: &str,
) -> Result<BTreeMap<String, TableOptions>, MigrationError> {
    type Row = (
        String,
        f64,
        HashMap<String, String>,
        HashMap<String, String>,
        HashMap<String, String>,
        i32,
        i32,
        String,
    );

    let prepared = session
        .prepare(
            "SELECT table_name, bloom_filter_fp_chance, caching, compaction, compression, \
             default_time_to_live, gc_grace_seconds, speculative_retry \
             FROM system_schema.tables WHERE keyspace_name = ?",
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut options: BTreeMap<String, TableOptions> = BTreeMap::new();

    for row in result.into_rows_result()?.rows::<Row>()? {
        let (table_name, bloom_filter_fp_chance, caching, compaction, compression,
            default_time_to_live, gc_grace_seconds, speculative_retry) =
            row.map_err(|_| MigrationError::InvalidMigrationData)?;
        options.insert(table_name, TableOptions {
            bloom_filter_fp_chance,
            caching: caching.into_iter().collect(),
            compaction: compaction.into_iter().collect(),
            compression: compression.into_iter().collect(),
            default_time_to_live,
            gc_grace_seconds,
            speculative_retry,
        });
    }
    Ok(options)
}

async fn query_types(
    session: &Session,
    keyspace: &str,
) -> Result<BTreeMap<String, Vec<FieldEntry>>, MigrationError> {
    let prepared = session
        .prepare(
            "SELECT type_name, field_names, field_types \
             FROM system_schema.types WHERE keyspace_name = ?",
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut types: BTreeMap<String, Vec<FieldEntry>> = BTreeMap::new();
    for row in result.into_rows_result()?.rows::<(String, Vec<String>, Vec<String>)>()? {
        let (type_name, field_names, field_types) =
            row.map_err(|_| MigrationError::InvalidMigrationData)?;
        let fields = field_names
            .into_iter()
            .zip(field_types)
            .map(|(name, cql_type)| FieldEntry { name, cql_type })
            .collect();
        types.insert(type_name, fields);
    }
    Ok(types)
}

async fn query_indexes(
    session: &Session,
    keyspace: &str,
) -> Result<Vec<(String, String, IndexEntry)>, MigrationError> {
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
        let (table_name, index_name, kind, options) =
            row.map_err(|_| MigrationError::InvalidMigrationData)?;
        indexes.push((
            table_name,
            index_name,
            IndexEntry { kind, options: options.into_iter().collect() },
        ));
    }
    Ok(indexes)
}

async fn query_functions(
    session: &Session,
    keyspace: &str,
) -> Result<BTreeMap<String, FunctionEntry>, MigrationError> {
    let prepared = session
        .prepare(
            "SELECT function_name, argument_types, argument_names, body, \
             called_on_null_input, language, return_type \
             FROM system_schema.functions WHERE keyspace_name = ?",
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut functions: BTreeMap<String, FunctionEntry> = BTreeMap::new();
    type Row = (String, Vec<String>, Vec<String>, String, bool, String, String);
    for row in result.into_rows_result()?.rows::<Row>()? {
        let (function_name, argument_types, argument_names, body, called_on_null_input,
            language, return_type) =
            row.map_err(|_| MigrationError::InvalidMigrationData)?;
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
    let prepared = session
        .prepare(
            "SELECT aggregate_name, argument_types, final_func, initcond, \
             return_type, state_func, state_type \
             FROM system_schema.aggregates WHERE keyspace_name = ?",
        )
        .await?;
    let result = session.execute(&prepared, (keyspace,)).await?;
    let mut aggregates: BTreeMap<String, AggregateEntry> = BTreeMap::new();
    type Row = (String, Vec<String>, Option<String>, Option<String>, String, String, String);
    for row in result.into_rows_result()?.rows::<Row>()? {
        let (aggregate_name, argument_types, final_func, initcond, return_type, state_func,
            state_type) =
            row.map_err(|_| MigrationError::InvalidMigrationData)?;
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

    fn make_schema(table_name: &str) -> DeterministicDbSchemaData {
        let mut columns = BTreeMap::new();
        columns.insert(
            "id".to_string(),
            ColumnEntry {
                kind: "partition_key".to_string(),
                position: 0,
                cql_type: "uuid".to_string(),
                clustering_order: "NONE".to_string(),
            },
        );
        let mut tables = BTreeMap::new();
        tables.insert(table_name.to_string(), TableEntry { columns, options: TableOptions::default() });
        DeterministicDbSchemaData {
            keyspace: KeyspaceEntry { replication: BTreeMap::new(), durable_writes: true },
            tables,
            views: BTreeMap::new(),
            user_defined_types: BTreeMap::new(),
            indexes: BTreeMap::new(),
            functions: BTreeMap::new(),
            aggregates: BTreeMap::new(),
        }
    }

    #[test]
    fn deterministic_hash_same_input() {
        let a = make_schema("users");
        let b = make_schema("users");
        assert_eq!(
            serde_json::to_string_pretty(&a).unwrap(),
            serde_json::to_string_pretty(&b).unwrap(),
        );
    }

    #[test]
    fn different_schemas_produce_different_output() {
        let a = make_schema("users");
        let b = make_schema("accounts");
        assert_ne!(
            serde_json::to_string_pretty(&a).unwrap(),
            serde_json::to_string_pretty(&b).unwrap(),
        );
    }

    #[test]
    fn empty_schema_serialises_without_panic() {
        let schema = DeterministicDbSchemaData {
            keyspace: KeyspaceEntry { replication: BTreeMap::new(), durable_writes: true },
            tables: BTreeMap::new(),
            views: BTreeMap::new(),
            user_defined_types: BTreeMap::new(),
            indexes: BTreeMap::new(),
            functions: BTreeMap::new(),
            aggregates: BTreeMap::new(),
        };
        let json = serde_json::to_string_pretty(&schema).unwrap();
        assert!(json.contains("tables"));
        assert!(json.contains("views"));
        assert!(json.contains("user_defined_types"));
        assert!(json.contains("indexes"));
        assert!(json.contains("functions"));
        assert!(json.contains("aggregates"));
    }
}
