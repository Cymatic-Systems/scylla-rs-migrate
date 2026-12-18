//! Finding the migration files of a directory and the module names they are declared as.

use proc_macro2::Ident;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

/// Lists the migration files in `dir` as `(file stem, module name)` pairs, sorted by module
/// name, which is the order migrations run in.
pub(crate) fn discover_modules(dir: &Path) -> Result<Vec<(String, String)>, String> {
    let stems = list_source_files(dir)?;
    let mut modules = stems
        .into_iter()
        .map(|stem| to_module_name(&stem).map(|module_name| (stem, module_name)))
        .collect::<Result<Vec<_>, _>>()?;
    modules.sort_by(|a, b| a.1.cmp(&b.1));
    if let Some(pair) = modules.windows(2).find(|pair| pair[0].1 == pair[1].1) {
        return Err(format!(
            "migration files `{}.rs` and `{}.rs` both map to module `{}`; rename one of them",
            pair[0].0, pair[1].0, pair[0].1
        ));
    }
    Ok(modules)
}

/// Converts a file stem to the module name it is declared as: `-` becomes `_`, and a
/// leading digit gets a `_` prefix.
fn to_module_name(stem: &str) -> Result<String, String> {
    let mut module_name = stem.replace('-', "_");
    if module_name.starts_with(|ch: char| ch.is_ascii_digit()) {
        module_name.insert(0, '_');
    }
    match syn::parse_str::<Ident>(&module_name) {
        Ok(_) => Ok(module_name),
        Err(_) => Err(format!(
            "migration file `{stem}.rs` does not map to a valid module name (`{module_name}`); \
             use only letters, digits, `_` and `-`, and avoid Rust keywords"
        )),
    }
}

fn list_source_files(dir: &Path) -> Result<Vec<String>, String> {
    let unreadable = |e: std::io::Error| format!("cannot read migrations directory `{}`: {e}", dir.display());
    let mut names = Vec::new();

    for entry in fs::read_dir(dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if !entry.file_type().map_err(unreadable)?.is_file() {
            continue;
        }

        let file_name = entry.file_name();
        if file_name == "mod.rs" || file_name == "lib.rs" || file_name == "main.rs" {
            continue;
        }

        if Path::new(&file_name).extension() == Some(OsStr::new("rs")) {
            let mut utf8 = file_name
                .into_string()
                .map_err(|name| format!("migration file name {name:?} is not valid UTF-8"))?;
            utf8.truncate(utf8.len() - ".rs".len());
            names.push(utf8);
        }
    }

    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::path::PathBuf;

    fn scratch_dir(name: &str, files: &[&str]) -> PathBuf {
        let dir = env::temp_dir().join(format!("scylla_rs_migrate_macros_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("nested.rs")).expect("create scratch dir");
        for file in files {
            fs::write(dir.join(file), "").expect("write scratch file");
        }
        dir
    }

    #[test]
    fn module_name_replaces_dashes_and_prefixes_digits() {
        // Given
        let stems = ["v1_create", "2024-create-users", "add-email"];

        // When
        let names: Vec<String> = stems.iter().map(|s| to_module_name(s).expect("valid")).collect();

        // Then
        assert_eq!(names, ["v1_create", "_2024_create_users", "add_email"]);
    }

    #[test]
    fn module_name_rejects_invalid_identifiers() {
        // Given
        let stems = ["fn", "self", "with space", "v1.2", ""];

        // When
        let results: Vec<_> = stems.iter().map(|s| to_module_name(s)).collect();

        // Then
        assert!(results.iter().all(Result::is_err), "{results:?}");
    }

    #[test]
    fn discovers_rust_files_sorted_by_module_name() {
        // Given
        let dir = scratch_dir("sorted", &["v2_b.rs", "v1_a.rs", "mod.rs", "notes.md", "v10-c.rs"]);

        // When
        let modules = discover_modules(&dir).expect("valid directory");

        // Then
        let names: Vec<&str> = modules.iter().map(|(_, m)| m.as_str()).collect();
        assert_eq!(names, ["v10_c", "v1_a", "v2_b"]);
        assert_eq!(modules[0].0, "v10-c");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_files_mapping_to_the_same_module() {
        // Given
        let dir = scratch_dir("duplicate", &["v1_create-users.rs", "v1_create_users.rs"]);

        // When
        let result = discover_modules(&dir);

        // Then
        assert!(matches!(result, Err(message) if message.contains("v1_create_users")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_files_with_invalid_module_names() {
        // Given
        let dir = scratch_dir("keyword", &["v1_ok.rs", "match.rs"]);

        // When
        let result = discover_modules(&dir);

        // Then
        assert!(matches!(result, Err(message) if message.contains("match.rs")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reports_unreadable_directory() {
        // Given
        let dir = env::temp_dir().join("scylla_rs_migrate_macros_does_not_exist");

        // When
        let result = discover_modules(&dir);

        // Then
        assert!(matches!(result, Err(message) if message.contains("cannot read migrations directory")));
    }
}
