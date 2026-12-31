use proc_macro::TokenStream;
use proc_macro2::{Ident, Span, TokenStream as TokenStream2, TokenTree};
use std::env;
use std::path::PathBuf;
use syn::punctuated::Punctuated;
use syn::{parse_macro_input, LitStr, Token};

mod discovery;

use discovery::discover_modules;

/// Declares the migration modules and generates the functions that run them, such as
/// `migrate_all`.
///
/// Two modes:
///
/// **Explicit list:** place in `migrations/mod.rs`, managed by `scylla-rs-migrate add`:
/// ```ignore
/// scylla_rs_migrate::define_migrations![v20241120153000_create_users, v20241120153100_add_email];
/// ```
///
/// **Discovery:** scans a directory, relative to `CARGO_MANIFEST_DIR`, at compile time. Cargo
/// does not recompile the crate when a file is added to that directory, so new migrations
/// need a `build.rs` with `cargo:rerun-if-changed` or another rebuild trigger:
/// ```ignore
/// scylla_rs_migrate::define_migrations!("src/migrations");
/// ```
///
/// See the `guide::define_migrations` and `guide::incremental_builds` modules of
/// `scylla-rs-migrate` for details.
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
/// Recorded migrations go through `run_migration` too, so a `FAILED` record or a checksum
/// mismatch stops the run before any pending migration runs, as in `migrate_all`.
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
         let pending = ::scylla_rs_migrate::get_pending_migrations(session, keyspace, metadata_keyspace, all_tags).await?;\n\
         let to_run: ::std::collections::HashSet<&'static str> = pending.iter().copied().take(count).collect();\n"
    ));

    for (file, module_name) in entries {
        code.push_str(&format!(
            "if to_run.contains(\"{module_name}\") || !pending.contains(&\"{module_name}\") {{ \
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

/// Expands `template` once for every migration file found in a directory, replacing each
/// `{}` with the migration's module name.
///
/// The directory is resolved and scanned as in the discovery mode of `define_migrations!`:
/// relative to `CARGO_MANIFEST_DIR`, with the same file rules, compile errors and rebuild
/// caveat, and in the order the migrations run. Each expansion must be valid where the macro
/// is invoked.
///
/// ```ignore
/// fn print_migration_names() {
///     scylla_rs_migrate::template!("src/migrations", "println!(\"{}\");");
/// }
/// ```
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
