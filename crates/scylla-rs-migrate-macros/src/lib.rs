use proc_macro::TokenStream;
use proc_macro2::{Ident, Span, TokenStream as TokenStream2, TokenTree};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::{env, fs};
use syn::punctuated::Punctuated;
use syn::{parse_macro_input, LitStr, Token};

/// Generates `mod` declarations and `pub async fn migrate_all` for a list of migration modules.
///
/// Two modes:
///
/// **Explicit list:** place in `migrations/mod.rs`, managed by `scylla-rs-migrate add`:
/// ```ignore
/// scylla_rs_migrate::define_migrations![v20241120153000_create_users, v20241120153100_add_email];
/// ```
///
/// **Discovery:** scans a directory at compile time (requires `build.rs` for incremental builds):
/// ```ignore
/// scylla_rs_migrate::define_migrations!("src/migrations");
/// ```
#[proc_macro]
pub fn define_migrations(input: TokenStream) -> TokenStream {
    let first = TokenStream2::from(input.clone()).into_iter().next();
    match first {
        Some(TokenTree::Literal(_)) => define_migrations_path(input),
        _ => define_migrations_explicit(input),
    }
}

fn define_migrations_path(input: TokenStream) -> TokenStream {
    let path_lit = parse_macro_input!(input as LitStr);
    let path = path_lit.value();

    let dir = resolve_dir(&path);
    let modules = match discover_modules(&dir) {
        Ok(modules) => modules,
        Err(message) => return compile_error(&path_lit, &message),
    };

    // Absolute paths make the generated `#[path]` and `include_str!` independent of which
    // file invokes the macro: both would otherwise resolve relative to the invoking file,
    // not to the scanned directory.
    let entries: Vec<(String, String)> = modules
        .into_iter()
        .map(|(stem, module_name)| (dir.join(format!("{stem}.rs")).to_string_lossy().into_owned(), module_name))
        .collect();

    generate_code_discovery(&entries)
}

fn resolve_dir(path: &str) -> PathBuf {
    match env::var_os("CARGO_MANIFEST_DIR") {
        Some(manifest_dir) => PathBuf::from(manifest_dir).join(path),
        None => PathBuf::from(path),
    }
}

fn compile_error(spanned: &LitStr, message: &str) -> TokenStream {
    syn::Error::new(spanned.span(), message).to_compile_error().into()
}

/// Lists the migration files in `dir` as `(file stem, module name)` pairs, sorted by module
/// name, which is the order migrations run in.
fn discover_modules(dir: &Path) -> Result<Vec<(String, String)>, String> {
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

fn define_migrations_explicit(input: TokenStream) -> TokenStream {
    let parsed = syn::parse::Parser::parse(
        Punctuated::<Ident, Token![,]>::parse_terminated,
        input,
    );
    let idents = match parsed {
        Ok(p) => p,
        Err(e) => return e.to_compile_error().into(),
    };
    let idents: Vec<Ident> = idents.into_iter().collect();
    if let Some(pair) = idents.windows(2).find(|pair| pair[0] >= pair[1]) {
        return syn::Error::new(
            pair[1].span(),
            format!(
                "migrations must be listed in strictly ascending order, because they run in name order: \
                 `{}` must come after `{}`",
                pair[0], pair[1]
            ),
        )
        .to_compile_error()
        .into();
    }
    let module_names: Vec<String> = idents.iter().map(ToString::to_string).collect();
    generate_code_explicit(&module_names)
}

fn generate_code_discovery(entries: &[(String, String)]) -> TokenStream {
    let mut code = String::new();

    for (file, module_name) in entries {
        code.push_str(&format!("#[path = {file:?}]\nmod {module_name};\n"));
    }

    let tags: Vec<String> = entries.iter().map(|(_, m)| format!("\"{m}\"")).collect();
    let tags_expr = tags.join(", ");

    // migrate_all
    code.push_str(
        "pub async fn migrate_all(\
            session: &::scylla_rs_migrate::Session, \
            keyspace: &str, \
            metadata_keyspace: &str, \
        ) -> ::core::result::Result<(), ::scylla_rs_migrate::MigrationError> {\n",
    );
    code.push_str(&format!(
        "::scylla_rs_migrate::check_missing_migrations(session, keyspace, metadata_keyspace, &[{tags_expr}]).await?;\n",
    ));
    for (file, module_name) in entries {
        code.push_str(&format!(
            "::scylla_rs_migrate::run_migration(session, keyspace, metadata_keyspace, \"{module_name}\", {module_name}::up, {module_name}::down, include_str!({file:?})).await?;\n"
        ));
    }
    code.push_str("::core::result::Result::Ok(())\n}\n");

    // pending_migrations
    code.push_str(&format!(
        "pub async fn pending_migrations(\
            session: &::scylla_rs_migrate::Session, \
            keyspace: &str, \
            metadata_keyspace: &str, \
        ) -> ::core::result::Result<::std::vec::Vec<&'static str>, ::scylla_rs_migrate::MigrationError> {{\
            ::scylla_rs_migrate::get_pending_migrations(session, keyspace, metadata_keyspace, &[{tags_expr}]).await\
        }}\n"
    ));

    // migrate_up
    code.push_str(&generate_migrate_up(entries));

    // migrate_down
    code.push_str(&generate_migrate_down(entries));

    code.parse().unwrap_or_else(|e| {
        syn::Error::new(Span::call_site(), format!("generated invalid code: {e}"))
            .to_compile_error()
            .into()
    })
}

fn generate_code_explicit(module_names: &[String]) -> TokenStream {
    // (file, module_name) pairs; files resolve relative to the invoking file, like `mod`.
    let entries: Vec<(String, String)> = module_names.iter().map(|n| (format!("{n}.rs"), n.clone())).collect();

    let mut code = String::new();

    for name in module_names {
        code.push_str(&format!("mod {name};\n"));
    }

    let tags: Vec<String> = module_names.iter().map(|n| format!("\"{n}\"")).collect();
    let tags_expr = tags.join(", ");

    // migrate_all
    code.push_str(
        "pub async fn migrate_all(\
            session: &::scylla_rs_migrate::Session, \
            keyspace: &str, \
            metadata_keyspace: &str, \
        ) -> ::core::result::Result<(), ::scylla_rs_migrate::MigrationError> {\n",
    );
    code.push_str(&format!(
        "::scylla_rs_migrate::check_missing_migrations(session, keyspace, metadata_keyspace, &[{tags_expr}]).await?;\n",
    ));
    for name in module_names {
        code.push_str(&format!(
            "::scylla_rs_migrate::run_migration(session, keyspace, metadata_keyspace, \"{name}\", {name}::up, {name}::down, include_str!(\"{name}.rs\")).await?;\n"
        ));
    }
    code.push_str("::core::result::Result::Ok(())\n}\n");

    // pending_migrations
    code.push_str(&format!(
        "pub async fn pending_migrations(\
            session: &::scylla_rs_migrate::Session, \
            keyspace: &str, \
            metadata_keyspace: &str, \
        ) -> ::core::result::Result<::std::vec::Vec<&'static str>, ::scylla_rs_migrate::MigrationError> {{\
            ::scylla_rs_migrate::get_pending_migrations(session, keyspace, metadata_keyspace, &[{tags_expr}]).await\
        }}\n"
    ));

    // migrate_up
    code.push_str(&generate_migrate_up(&entries));

    // migrate_down
    code.push_str(&generate_migrate_down(&entries));

    code.parse().unwrap_or_else(|e| {
        syn::Error::new(Span::call_site(), format!("generated invalid code: {e}"))
            .to_compile_error()
            .into()
    })
}

/// Generates the `migrate_up(session, keyspace, metadata_keyspace, count)` function.
///
/// Each entry is `(file, module_name)`, where `file` is the path passed to `include_str!`:
/// absolute in discovery mode, `"{module_name}.rs"` (relative to the invoking file) in
/// explicit mode.
fn generate_migrate_up(entries: &[(String, String)]) -> String {
    let mut code = String::new();
    let count_param = if entries.is_empty() { "_count" } else { "count" };
    code.push_str(&format!(
        "pub async fn migrate_up(\
            session: &::scylla_rs_migrate::Session, \
            keyspace: &str, \
            metadata_keyspace: &str, \
            {count_param}: usize, \
        ) -> ::core::result::Result<(), ::scylla_rs_migrate::MigrationError> {{\n"
    ));

    if entries.is_empty() {
        code.push_str("::core::result::Result::Ok(())\n}\n");
        return code;
    }

    let tags: Vec<String> = entries.iter().map(|(_, m)| format!("\"{m}\"")).collect();
    let tags_expr = tags.join(", ");

    code.push_str(&format!(
        "let all_tags: &[&str] = &[{tags_expr}];\n\
         ::scylla_rs_migrate::check_missing_migrations(session, keyspace, metadata_keyspace, all_tags).await?;\n\
         let pending: ::std::collections::HashSet<&'static str> = \
         ::scylla_rs_migrate::get_pending_migrations(session, keyspace, metadata_keyspace, all_tags)\
         .await?.into_iter().take(count).collect();\n"
    ));

    for (file, module_name) in entries {
        code.push_str(&format!(
            "if pending.contains(\"{module_name}\") {{ \
            ::scylla_rs_migrate::run_migration(session, keyspace, metadata_keyspace, \"{module_name}\", \
            {module_name}::up, {module_name}::down, include_str!({file:?})).await?; }}\n"
        ));
    }

    code.push_str("::core::result::Result::Ok(())\n}\n");
    code
}

/// Generates the `migrate_down(session, keyspace, metadata_keyspace, count)` function.
///
/// Migrations are rolled back in reverse declaration order.
fn generate_migrate_down(entries: &[(String, String)]) -> String {
    let mut code = String::new();
    let count_param = if entries.is_empty() { "_count" } else { "count" };
    code.push_str(&format!(
        "pub async fn migrate_down(\
            session: &::scylla_rs_migrate::Session, \
            keyspace: &str, \
            metadata_keyspace: &str, \
            {count_param}: usize, \
        ) -> ::core::result::Result<(), ::scylla_rs_migrate::MigrationError> {{\n"
    ));

    if entries.is_empty() {
        code.push_str("::core::result::Result::Ok(())\n}\n");
        return code;
    }

    code.push_str(
        "let applied = ::scylla_rs_migrate::get_executed_migrations(session, keyspace, metadata_keyspace).await?;\n\
         let mut remaining = count;\n"
    );

    for (_, module_name) in entries.iter().rev() {
        code.push_str(&format!(
            "if remaining > 0 && applied.contains(\"{module_name}\") {{ \
            ::scylla_rs_migrate::rollback_migration(session, keyspace, metadata_keyspace, \"{module_name}\", \
            {module_name}::down).await?; \
            remaining -= 1; }}\n"
        ));
    }

    code.push_str("let _ = remaining;\n::core::result::Result::Ok(())\n}\n");
    code
}

#[proc_macro]
pub fn template(input: TokenStream) -> TokenStream {
    use syn::parse::{Parse, ParseStream};
    use syn::token::Comma;

    struct Args {
        path: LitStr,
        template: LitStr,
    }

    impl Parse for Args {
        fn parse(input: ParseStream) -> syn::Result<Self> {
            let path: LitStr = input.parse()?;
            input.parse::<Comma>()?;
            let template: LitStr = input.parse()?;
            Ok(Args { path, template })
        }
    }

    let args = parse_macro_input!(input as Args);
    let template = args.template.value();

    let modules = match discover_modules(&resolve_dir(&args.path.value())) {
        Ok(modules) => modules,
        Err(message) => return compile_error(&args.path, &message),
    };

    let expanded: TokenStream2 = modules
        .into_iter()
        .map(|(_, module_name)| {
            template.replace("{}", &module_name).parse::<TokenStream2>().unwrap_or_else(|e| {
                syn::Error::new(args.template.span(), format!("invalid template: {e}")).to_compile_error()
            })
        })
        .collect();
    TokenStream::from(expanded)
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
