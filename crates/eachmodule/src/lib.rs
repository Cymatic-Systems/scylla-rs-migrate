use proc_macro::TokenStream;
use proc_macro2::{Ident, Span, TokenStream as TokenStream2, TokenTree};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::{env, fs, io};
use syn::punctuated::Punctuated;
use syn::{parse_macro_input, LitStr, Token};

#[allow(dead_code)]
enum Error {
    Io(io::Error),
    Utf8(OsString),
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Error::Io(err)
    }
}

type Result<T> = std::result::Result<T, Error>;

/// Generates `mod` declarations and `pub async fn migrate_all` for a list of migration modules.
///
/// Two modes:
///
/// **Explicit list** — place in `migrations/mod.rs`, managed by `scylla-rs-migrate add`:
/// ```ignore
/// scylla_rs_migrate::define_migrations![v202411201530_create_users, v202411201531_add_email];
/// ```
///
/// **Discovery** — scans a directory at compile time (requires `build.rs` for incremental builds):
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

    let dir = match env::var_os("CARGO_MANIFEST_DIR") {
        Some(manifest_dir) => PathBuf::from(manifest_dir).join(&path),
        None => PathBuf::from(&path),
    };

    let Ok(stems) = list_source_files(dir) else { return TokenStream::new() };

    // Build (stem, module_name) pairs. When they differ, a #[path] attribute is needed.
    let entries: Vec<(String, String)> = stems
        .into_iter()
        .map(|s| {
            let m = to_module_name(s.clone());
            (s, m)
        })
        .collect();

    generate_code_discovery(&entries)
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
    let module_names: Vec<String> = idents.into_iter().map(|i| i.to_string()).collect();
    generate_code_explicit(&module_names)
}

fn generate_code_discovery(entries: &[(String, String)]) -> TokenStream {
    let mut code = String::new();

    for (stem, module_name) in entries {
        if stem != module_name {
            code.push_str(&format!("#[path = \"{stem}.rs\"]\n"));
        }
        code.push_str(&format!("mod {module_name};\n"));
    }

    code.push_str(
        "pub async fn migrate_all(\
            session: &::scylla_rs_migrate::Session, \
            keyspace: &str, \
            metadata_keyspace: &str, \
        ) -> ::core::result::Result<(), ::scylla_rs_migrate::MigrationError> {\n",
    );

    let tags: Vec<String> = entries.iter().map(|(_, m)| format!("\"{m}\"")).collect();
    code.push_str(&format!(
        "::scylla_rs_migrate::check_missing_migrations(session, keyspace, metadata_keyspace, &[{}]).await?;\n",
        tags.join(", ")
    ));

    for (stem, module_name) in entries {
        code.push_str(&format!(
            "::scylla_rs_migrate::run_migration(session, keyspace, metadata_keyspace, \"{module_name}\", {module_name}::up, {module_name}::down, include_str!(\"{stem}.rs\")).await?;\n"
        ));
    }

    code.push_str("::core::result::Result::Ok(())\n}\n");

    let tags_expr = tags.join(", ");
    code.push_str(&format!(
        "pub async fn pending_migrations(\
            session: &::scylla_rs_migrate::Session, \
            keyspace: &str, \
            metadata_keyspace: &str, \
        ) -> ::core::result::Result<::std::vec::Vec<&'static str>, ::scylla_rs_migrate::MigrationError> {{\
            ::scylla_rs_migrate::get_pending_migrations(session, keyspace, metadata_keyspace, &[{tags_expr}]).await\
        }}\n"
    ));

    code.parse().unwrap_or_else(|e| {
        syn::Error::new(Span::call_site(), format!("generated invalid code: {e}"))
            .to_compile_error()
            .into()
    })
}

fn generate_code_explicit(module_names: &[String]) -> TokenStream {
    let mut code = String::new();

    for name in module_names {
        code.push_str(&format!("mod {name};\n"));
    }

    code.push_str(
        "pub async fn migrate_all(\
            session: &::scylla_rs_migrate::Session, \
            keyspace: &str, \
            metadata_keyspace: &str, \
        ) -> ::core::result::Result<(), ::scylla_rs_migrate::MigrationError> {\n",
    );

    let tags: Vec<String> = module_names.iter().map(|n| format!("\"{n}\"")).collect();
    code.push_str(&format!(
        "::scylla_rs_migrate::check_missing_migrations(session, keyspace, metadata_keyspace, &[{}]).await?;\n",
        tags.join(", ")
    ));

    for name in module_names {
        code.push_str(&format!(
            "::scylla_rs_migrate::run_migration(session, keyspace, metadata_keyspace, \"{name}\", {name}::up, {name}::down, include_str!(\"{name}.rs\")).await?;\n"
        ));
    }

    code.push_str("::core::result::Result::Ok(())\n}\n");

    let tags_expr = tags.join(", ");
    code.push_str(&format!(
        "pub async fn pending_migrations(\
            session: &::scylla_rs_migrate::Session, \
            keyspace: &str, \
            metadata_keyspace: &str, \
        ) -> ::core::result::Result<::std::vec::Vec<&'static str>, ::scylla_rs_migrate::MigrationError> {{\
            ::scylla_rs_migrate::get_pending_migrations(session, keyspace, metadata_keyspace, &[{tags_expr}]).await\
        }}\n"
    ));

    code.parse().unwrap_or_else(|e| {
        syn::Error::new(Span::call_site(), format!("generated invalid code: {e}"))
            .to_compile_error()
            .into()
    })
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
    let path = args.path.value();
    let template = args.template.value();

    let dir = match env::var_os("CARGO_MANIFEST_DIR") {
        Some(manifest_dir) => PathBuf::from(manifest_dir).join(path),
        None => PathBuf::from(path),
    };

    if let Ok(file_names) = list_source_files(dir) {
        let x: TokenStream2 = file_names
            .into_iter()
            .map(to_module_name)
            .map(|module_name| {
                template
                    .replace("{}", &module_name)
                    .parse::<TokenStream2>()
                    .unwrap_or_else(|e| {
                        syn::Error::new(Span::call_site(), format!("invalid template: {e}"))
                            .to_compile_error()
                    })
            })
            .collect();
        return TokenStream::from(x);
    }
    TokenStream::new()
}

fn to_module_name(name: String) -> String {
    let mut module_name = name.replace('-', "_");
    if module_name.starts_with(|ch: char| ch.is_ascii_digit()) {
        module_name.insert(0, '_');
    }
    Ident::new(&module_name, Span::call_site()).to_string()
}

fn list_source_files<P: AsRef<Path>>(dir: P) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut failures = Vec::new();

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }

        let file_name = entry.file_name();
        if file_name == "mod.rs" || file_name == "lib.rs" || file_name == "main.rs" {
            continue;
        }

        let path = Path::new(&file_name);
        if path.extension() == Some(OsStr::new("rs")) {
            match file_name.into_string() {
                Ok(mut utf8) => {
                    utf8.truncate(utf8.len() - ".rs".len());
                    names.push(utf8);
                }
                Err(non_utf8) => {
                    failures.push(non_utf8);
                }
            }
        }
    }

    failures.sort();
    if let Some(failure) = failures.into_iter().next() {
        return Err(Error::Utf8(failure));
    }

    names.sort();
    Ok(names)
}
