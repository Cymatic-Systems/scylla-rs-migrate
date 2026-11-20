use scylla::transport::topology::{Keyspace, MaterializedView, Table, UserDefinedType};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

/// This struct is a deterministic and serializable version of Scylla's [`scylla::transport::topology::Keyspace`] type
/// used for converting the current schema into serializable objects that can be used to create a hash of the schema
#[derive(Serialize)]
pub struct DeterministicDbSchemaData {
    pub tables: BTreeMap<String, SerializableTable>,
    pub views: BTreeMap<String, SerializableMaterializedView>,
    pub user_defined_types: BTreeMap<String, SerializableUserDefinedType>,
}

/// Custom serializable version of [`scylla::transport::topology::Table`]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SerializableTable {
    pub columns: BTreeMap<String, String>,
    pub partition_key: Vec<String>,
    pub clustering_key: Vec<String>,
    pub partitioner: Option<String>,
}

/// Custom serializable version of [`scylla::transport::topology::MaterializedView`]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SerializableMaterializedView {
    pub view_metadata: SerializableTable,
    pub base_table_name: String,
}

/// Custom serializable version of [`scylla::transport::topology::UserDefinedType`]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SerializableUserDefinedType {
    pub name: String,
    pub keyspace: String,
    pub field_types: String,
}

/// Transforms an input [`HashMap`] into [`BTreeMap`] (sorted hashmap) using a converter function
fn convert_and_sort<K, V, S>(input: &HashMap<K, V>, converter: impl Fn(&V) -> S) -> BTreeMap<K, S>
where
    K: Ord + Clone,
    V: Clone,
{
    input
        .iter()
        .map(|(key, value)| (key.clone(), converter(value)))
        .collect()
}

impl From<&Keyspace> for DeterministicDbSchemaData {
    fn from(value: &Keyspace) -> Self {
        DeterministicDbSchemaData {
            tables: convert_and_sort(&value.tables, |v| SerializableTable::from(v.clone())),
            user_defined_types: convert_and_sort(&value.user_defined_types, |v| {
                SerializableUserDefinedType::from(v.clone())
            }),
            views: convert_and_sort(&value.views, |v| {
                SerializableMaterializedView::from(v.clone())
            }),
        }
    }
}

impl From<Table> for SerializableTable {
    /// Converts [`scylla::transport::topology::Table`] into [`SerializableTable`] by simplifying
    /// the internal types with [`format!`]
    fn from(table: Table) -> Self {
        let mut columns = table
            .columns
            .iter()
            // Not all Scylla types derive Display (to_string is not available),
            // but all types derive Debug, so `format!` works, and we dont need to handle
            // every possible value when using `format!`, however there's a little risk of types changing
            // between different driver versions
            .map(|(k, v)| (k.clone(), format!("(type:{:?},kind:{:?})", v.type_, v.kind)))
            .collect::<Vec<_>>();
        columns.sort_by(|a, b| a.0.cmp(&b.0));

        SerializableTable {
            clustering_key: table.clustering_key,
            columns: BTreeMap::from_iter(columns),
            partition_key: table.partition_key,
            partitioner: table.partitioner,
        }
    }
}

impl From<Arc<UserDefinedType>> for SerializableUserDefinedType {
    fn from(value: Arc<UserDefinedType>) -> Self {
        SerializableUserDefinedType {
            name: value.name.clone(),
            keyspace: value.keyspace.clone(),
            field_types: value
                .field_types
                .iter()
                .map(|(f, t)| format!("(field:{:?},type:{:?})", f, t))
                .collect::<Vec<_>>()
                .join(","),
        }
    }
}

impl From<MaterializedView> for SerializableMaterializedView {
    fn from(view: MaterializedView) -> Self {
        SerializableMaterializedView {
            base_table_name: view.base_table_name,
            view_metadata: SerializableTable::from(view.view_metadata),
        }
    }
}
