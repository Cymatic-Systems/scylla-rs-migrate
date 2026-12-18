//! Human-readable differences between two JSON values.

use serde_json::Value;

/// Lists the differences between `old` and `new` as entries such as `added a.b`,
/// `removed a.c` or `changed a.d`, where the path joins object keys with `.`.
///
/// Objects are compared key by key; any other value (including arrays) is compared as a
/// whole.
pub(crate) fn diff(old: &Value, new: &Value) -> Vec<String> {
    let mut differences = Vec::new();
    diff_values("", old, new, &mut differences);
    differences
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn equal_values_have_no_differences() {
        // Given
        let value = json!({"a": {"b": [1, 2]}, "c": "x"});

        // When
        let differences = diff(&value, &value);

        // Then
        assert!(differences.is_empty());
    }

    #[test]
    fn reports_nested_paths() {
        // Given
        let old = json!({"a": {"b": 1, "c": 2}});
        let new = json!({"a": {"b": 3, "d": 4}});

        // When
        let differences = diff(&old, &new);

        // Then
        assert_eq!(differences, ["changed a.b", "removed a.c", "added a.d"]);
    }

    #[test]
    fn compares_arrays_and_type_changes_as_a_whole() {
        // Given
        let old = json!({"list": [1, 2], "kind": {"x": 1}});
        let new = json!({"list": [2, 1], "kind": "x"});

        // When
        let differences = diff(&old, &new);

        // Then
        assert_eq!(differences, ["changed kind", "changed list"]);
    }
}
