use chrono::Local;
use clap::{Parser, Subcommand};
use std::{fs, path::PathBuf, process};
use scylla_rs_migrate::{cli, METADATA_KEYSPACE};

#[derive(Parser)]
#[command(name = "scylla-rs-migrate", version, about = "ScyllaDB / Cassandra migration tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Scaffold a new Rust migration file and register it in mod.rs (explicit mode)
    Add {
        /// Migration name, e.g. `create_users`
        name: String,
        /// Directory to create the file in (default: `src/migrations`)
        #[arg(long, default_value = "src/migrations")]
        path: PathBuf,
    },
    /// Run pending migrations (requires a migration binary in the current project)
    Run {
        #[arg(long, env = "SCYLLA_URI", default_value = "localhost:9042")]
        uri: String,

        #[arg(long, env = "SCYLLA_KEYSPACE")]
        keyspace: String,

        #[arg(long, env = "SCYLLA_USER")]
        user: Option<String>,

        #[arg(long, env = "SCYLLA_PASSWORD")]
        password: Option<String>,

        /// Keyspace used to store migration metadata (default: `scylla_rs_migrate`)
        #[arg(long, env = "SCYLLA_METADATA_KEYSPACE", default_value = METADATA_KEYSPACE)]
        metadata_keyspace: String,

        /// Name of the cargo binary to run (default: `migrate`)
        #[arg(long, default_value = "migrate")]
        bin: String,

        /// Apply at most N pending migrations instead of all. Sets SCYLLA_MIGRATE_LIMIT in
        /// the environment of the migration binary; the binary must call `cli::run_partial`
        /// when this variable is present.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Roll back the last N applied migrations (requires a migration binary in the current project)
    Rollback {
        #[arg(long, env = "SCYLLA_URI", default_value = "localhost:9042")]
        uri: String,

        #[arg(long, env = "SCYLLA_KEYSPACE")]
        keyspace: String,

        #[arg(long, env = "SCYLLA_USER")]
        user: Option<String>,

        #[arg(long, env = "SCYLLA_PASSWORD")]
        password: Option<String>,

        /// Keyspace used to store migration metadata (default: `scylla_rs_migrate`)
        #[arg(long, env = "SCYLLA_METADATA_KEYSPACE", default_value = METADATA_KEYSPACE)]
        metadata_keyspace: String,

        /// Number of migrations to roll back (default: 1). Sets SCYLLA_ROLLBACK_COUNT in
        /// the environment of the migration binary; the binary must call `cli::rollback`
        /// when this variable is present.
        #[arg(long, default_value = "1")]
        count: usize,

        /// Name of the cargo binary to run (default: `migrate`)
        #[arg(long, default_value = "migrate")]
        bin: String,
    },
    /// Mark existing migrations as applied without running their `up` functions
    Baseline {
        #[arg(long, env = "SCYLLA_URI", default_value = "localhost:9042")]
        uri: String,

        #[arg(long, env = "SCYLLA_KEYSPACE")]
        keyspace: String,

        #[arg(long, env = "SCYLLA_USER")]
        user: Option<String>,

        #[arg(long, env = "SCYLLA_PASSWORD")]
        password: Option<String>,

        /// Keyspace used to store migration metadata (default: `scylla_rs_migrate`)
        #[arg(long, env = "SCYLLA_METADATA_KEYSPACE", default_value = METADATA_KEYSPACE)]
        metadata_keyspace: String,

        /// Directory containing the migration source files (default: `src/migrations`)
        #[arg(long, default_value = "src/migrations")]
        path: PathBuf,
    },
    /// Show applied and failed migrations recorded in the database
    Status {
        #[arg(long, env = "SCYLLA_URI", default_value = "localhost:9042")]
        uri: String,

        #[arg(long, env = "SCYLLA_KEYSPACE")]
        keyspace: String,

        #[arg(long, env = "SCYLLA_USER")]
        user: Option<String>,

        #[arg(long, env = "SCYLLA_PASSWORD")]
        password: Option<String>,

        /// Keyspace used to store migration metadata (default: `scylla_rs_migrate`)
        #[arg(long, env = "SCYLLA_METADATA_KEYSPACE", default_value = METADATA_KEYSPACE)]
        metadata_keyspace: String,
    },
    /// Update stored checksums for all applied migrations in a directory
    RevalidateAll {
        #[arg(long, env = "SCYLLA_URI", default_value = "localhost:9042")]
        uri: String,

        #[arg(long, env = "SCYLLA_KEYSPACE")]
        keyspace: String,

        #[arg(long, env = "SCYLLA_USER")]
        user: Option<String>,

        #[arg(long, env = "SCYLLA_PASSWORD")]
        password: Option<String>,

        /// Keyspace used to store migration metadata (default: `scylla_rs_migrate`)
        #[arg(long, env = "SCYLLA_METADATA_KEYSPACE", default_value = METADATA_KEYSPACE)]
        metadata_keyspace: String,

        /// Directory containing the migration source files (default: `src/migrations`)
        #[arg(long, default_value = "src/migrations")]
        path: PathBuf,
    },
    /// Update the stored checksum for a migration whose source was intentionally changed
    Revalidate {
        /// Name of the migration to revalidate, e.g. `v202411201530_create_users`
        name: String,

        #[arg(long, env = "SCYLLA_URI", default_value = "localhost:9042")]
        uri: String,

        #[arg(long, env = "SCYLLA_KEYSPACE")]
        keyspace: String,

        #[arg(long, env = "SCYLLA_USER")]
        user: Option<String>,

        #[arg(long, env = "SCYLLA_PASSWORD")]
        password: Option<String>,

        /// Keyspace used to store migration metadata (default: `scylla_rs_migrate`)
        #[arg(long, env = "SCYLLA_METADATA_KEYSPACE", default_value = METADATA_KEYSPACE)]
        metadata_keyspace: String,

        /// Directory containing the migration source files (default: `src/migrations`)
        #[arg(long, default_value = "src/migrations")]
        path: PathBuf,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    match cli.command {
        Command::Add { name, path } => cmd_add(&name, &path),
        Command::Run { uri, keyspace, user, password, metadata_keyspace, bin, limit } => {
            cmd_run(&uri, &keyspace, user.as_deref(), password.as_deref(), &metadata_keyspace, &bin, limit);
        }
        Command::Rollback { uri, keyspace, user, password, metadata_keyspace, count, bin } => {
            cmd_rollback(&uri, &keyspace, user.as_deref(), password.as_deref(), &metadata_keyspace, count, &bin);
        }
        Command::RevalidateAll { uri, keyspace, user, password, metadata_keyspace, path } => {
            cmd_revalidate_all(&uri, &keyspace, user.as_deref(), password.as_deref(), &metadata_keyspace, &path)
                .await;
        }
        Command::Baseline { uri, keyspace, user, password, metadata_keyspace, path } => {
            cmd_baseline(&uri, &keyspace, user.as_deref(), password.as_deref(), &metadata_keyspace, &path)
                .await;
        }
        Command::Status { uri, keyspace, user, password, metadata_keyspace } => {
            cmd_status(&uri, &keyspace, user.as_deref(), password.as_deref(), &metadata_keyspace)
                .await;
        }
        Command::Revalidate { name, uri, keyspace, user, password, metadata_keyspace, path } => {
            cmd_revalidate(&name, &uri, &keyspace, user.as_deref(), password.as_deref(), &metadata_keyspace, &path)
                .await;
        }
    }
}

enum ModRsAction {
    Update(String),
    PrintDiscoveryNote,
    Nothing,
}

fn cmd_add(name: &str, path: &PathBuf) {
    fs::create_dir_all(path).unwrap_or_else(|e| {
        eprintln!("Failed to create directory {}: {}", path.display(), e);
        process::exit(1);
    });

    let timestamp = Local::now().format("%Y%m%d%H%M");
    let filename = format!("v{timestamp}_{name}.rs");
    let file_path = path.join(&filename);
    let stem = filename.trim_end_matches(".rs");
    let module_name = module_name_from_stem(stem);
    let mod_rs_path = path.join("mod.rs");

    // Determine what to do with mod.rs (and validate for duplicates) BEFORE writing
    // the migration file so that an error leaves the filesystem untouched.
    let mod_rs_action = if mod_rs_path.exists() {
        let content = fs::read_to_string(&mod_rs_path).unwrap_or_else(|e| {
            eprintln!("Failed to read {}: {}", mod_rs_path.display(), e);
            process::exit(1);
        });
        match update_explicit_mod_rs(&content, &module_name) {
            Ok(updated) => ModRsAction::Update(updated),
            Err(ModRsUpdateError::DiscoveryMode) => ModRsAction::PrintDiscoveryNote,
            Err(ModRsUpdateError::NoInvocation) => ModRsAction::Nothing,
            Err(e) => {
                eprintln!("Failed to update {}: {}", mod_rs_path.display(), e);
                process::exit(1);
            }
        }
    } else {
        ModRsAction::Nothing
    };

    let template = format!(
        r#"use scylla_rs_migrate::{{MigrationError, Session}};

pub async fn up(_session: &Session) -> Result<(), MigrationError> {{
    Ok(())
}}

pub async fn down(_session: &Session) -> Result<(), MigrationError> {{
    Ok(())
}}
"#
    );

    fs::write(&file_path, &template).unwrap_or_else(|e| {
        eprintln!("Failed to write {}: {}", file_path.display(), e);
        process::exit(1);
    });

    println!("Created {}", file_path.display());

    match mod_rs_action {
        ModRsAction::Update(updated) => {
            fs::write(&mod_rs_path, updated).unwrap_or_else(|e| {
                eprintln!("Failed to write {}: {}", mod_rs_path.display(), e);
                process::exit(1);
            });
            println!("Updated {} (added {})", mod_rs_path.display(), module_name);
        }
        ModRsAction::PrintDiscoveryNote => {
            println!(
                "Note: {} uses discovery mode; {} will be picked up on the next clean build",
                mod_rs_path.display(),
                filename
            );
        }
        ModRsAction::Nothing => {}
    }
}

async fn connect_session(
    uri: &str,
    keyspace: &str,
    user: Option<&str>,
    password: Option<&str>,
    metadata_keyspace: &str,
) -> scylla_rs_migrate::Session {
    let config = cli::Config {
        uri: uri.to_owned(),
        keyspace: keyspace.to_owned(),
        user: user.map(str::to_owned),
        password: password.map(str::to_owned),
        lock_timeout_secs: 300,
        metadata_keyspace: metadata_keyspace.to_owned(),
    };
    cli::connect(&config).await.unwrap_or_else(|e| {
        eprintln!("Failed to connect to {uri}: {e}");
        process::exit(1);
    })
}

fn read_migration_entries(path: &PathBuf) -> Vec<(String, std::path::PathBuf)> {
    let mut entries: Vec<(String, std::path::PathBuf)> = fs::read_dir(path)
        .unwrap_or_else(|e| {
            eprintln!("Failed to read directory {}: {e}", path.display());
            process::exit(1);
        })
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if name == "mod.rs" || name == "lib.rs" || name == "main.rs" {
                return None;
            }
            if !name.ends_with(".rs") {
                return None;
            }
            let stem = name.trim_end_matches(".rs").to_owned();
            let tag = module_name_from_stem(&stem);
            Some((tag, e.path()))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

fn module_name_from_stem(stem: &str) -> String {
    let mut name = stem.replace('-', "_");
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        name.insert(0, '_');
    }
    name
}

#[derive(Debug)]
enum ModRsUpdateError {
    ParseFile(String),
    ParseArguments(String),
    NoInvocation,
    MultipleInvocations(usize),
    DiscoveryMode,
    AlreadyPresent(String),
}

impl std::fmt::Display for ModRsUpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ParseFile(e) => write!(f, "failed to parse mod.rs: {e}"),
            Self::ParseArguments(e) => write!(f, "malformed define_migrations! arguments: {e}"),
            Self::NoInvocation => write!(f, "no define_migrations! invocation found in mod.rs"),
            Self::MultipleInvocations(n) => write!(
                f,
                "{n} define_migrations! invocations found in mod.rs; there must be exactly one"
            ),
            Self::DiscoveryMode => write!(
                f,
                "mod.rs uses discovery mode; files are picked up automatically"
            ),
            Self::AlreadyPresent(m) => {
                write!(f, "'{m}' is already listed in define_migrations!")
            }
        }
    }
}

/// Parses `content` as Rust source, finds the single `define_migrations![]` invocation,
/// inserts `new_module` in sorted order, and returns the updated canonical file content.
///
/// Returns `Err` if:
/// - the file cannot be parsed as Rust
/// - there are zero or more than one `define_migrations!` invocations
/// - the invocation is in discovery (string literal) mode
/// - `new_module` is already in the list
/// - the token stream inside the invocation is not a valid comma-separated identifier list
fn update_explicit_mod_rs(content: &str, new_module: &str) -> Result<String, ModRsUpdateError> {
    let file =
        syn::parse_file(content).map_err(|e| ModRsUpdateError::ParseFile(e.to_string()))?;

    let found: Vec<&syn::ItemMacro> = file
        .items
        .iter()
        .filter_map(|item| {
            let syn::Item::Macro(m) = item else {
                return None;
            };
            let last = m.mac.path.segments.last()?;
            if last.ident == "define_migrations" { Some(m) } else { None }
        })
        .collect();

    match found.len() {
        0 => return Err(ModRsUpdateError::NoInvocation),
        1 => {}
        n => return Err(ModRsUpdateError::MultipleInvocations(n)),
    }

    let tokens = found[0].mac.tokens.clone();

    if let Some(proc_macro2::TokenTree::Literal(_)) = tokens.clone().into_iter().next() {
        return Err(ModRsUpdateError::DiscoveryMode);
    }

    use syn::parse::Parser;
    let existing =
        syn::punctuated::Punctuated::<syn::Ident, syn::Token![,]>::parse_terminated
            .parse2(tokens)
            .map_err(|e| ModRsUpdateError::ParseArguments(e.to_string()))?;

    let mut idents: Vec<String> = existing.iter().map(|i| i.to_string()).collect();

    if idents.iter().any(|s| s == new_module) {
        return Err(ModRsUpdateError::AlreadyPresent(new_module.to_owned()));
    }

    idents.push(new_module.to_owned());
    idents.sort();

    Ok(render_explicit_mod_rs(&idents))
}

fn render_explicit_mod_rs(idents: &[String]) -> String {
    if idents.is_empty() {
        return "scylla_rs_migrate::define_migrations![];\n".to_owned();
    }
    let mut out = "scylla_rs_migrate::define_migrations![\n".to_owned();
    for id in idents {
        out.push_str(&format!("    {id},\n"));
    }
    out.push_str("];\n");
    out
}

async fn cmd_baseline(
    uri: &str,
    keyspace: &str,
    user: Option<&str>,
    password: Option<&str>,
    metadata_keyspace: &str,
    path: &PathBuf,
) {
    let session = connect_session(uri, keyspace, user, password, metadata_keyspace).await;

    scylla_rs_migrate::metadata::setup::execute(&session, keyspace, metadata_keyspace)
        .await
        .unwrap_or_else(|e| {
            eprintln!("Failed to set up metadata tables: {e}");
            process::exit(1);
        });

    let entries = read_migration_entries(path);

    if entries.is_empty() {
        println!("No migration files found in {}.", path.display());
        return;
    }

    let mut baselined = 0usize;
    let mut skipped = 0usize;

    for (tag, file_path) in &entries {
        let source = fs::read_to_string(file_path).unwrap_or_else(|e| {
            eprintln!("Failed to read {}: {e}", file_path.display());
            process::exit(1);
        });

        let already_recorded = scylla_rs_migrate::metadata::common::fetch_migration_state(
            &session, keyspace, metadata_keyspace, tag,
        )
        .await
        .unwrap_or_else(|e| {
            eprintln!("Failed to query state for '{tag}': {e}");
            process::exit(1);
        })
        .is_some();

        if already_recorded {
            println!("  SKIPPED    {tag}  (already recorded)");
            skipped += 1;
            continue;
        }

        scylla_rs_migrate::baseline_migration(&session, keyspace, metadata_keyspace, tag, &source)
            .await
            .unwrap_or_else(|e| {
                eprintln!("Failed to baseline '{tag}': {e}");
                process::exit(1);
            });

        println!("  BASELINED  {tag}");
        baselined += 1;
    }

    println!("\n{baselined} baselined, {skipped} skipped.");
}

async fn cmd_status(
    uri: &str,
    keyspace: &str,
    user: Option<&str>,
    password: Option<&str>,
    metadata_keyspace: &str,
) {
    let session = connect_session(uri, keyspace, user, password, metadata_keyspace).await;

    let prepared = session
        .prepare(format!(
            "SELECT name, status, applied_at FROM {metadata_keyspace}.migrations WHERE ks = ?"
        ))
        .await
        .unwrap_or_else(|e| {
            eprintln!("Failed to prepare status query: {e}");
            eprintln!("Has `migrate` been run at least once against this keyspace?");
            process::exit(1);
        });

    let result = session
        .execute(&prepared, (keyspace,))
        .await
        .unwrap_or_else(|e| {
            eprintln!("Failed to query migration records: {e}");
            process::exit(1);
        });

    let rows_result = result.into_rows_result().unwrap_or_else(|e| {
        eprintln!("Failed to read query results: {e}");
        process::exit(1);
    });

    let mut records: Vec<(String, String, Option<chrono::DateTime<chrono::Utc>>)> = rows_result
        .rows::<(String, Option<String>, Option<chrono::DateTime<chrono::Utc>>)>()
        .unwrap_or_else(|e| {
            eprintln!("Failed to deserialize migration records: {e}");
            process::exit(1);
        })
        .filter_map(|r| r.ok())
        .map(|(name, status, applied_at)| {
            (name, status.unwrap_or_else(|| "UNKNOWN".to_owned()), applied_at)
        })
        .collect();

    if records.is_empty() {
        println!("No migrations recorded for keyspace '{keyspace}'.");
        return;
    }

    // Rows come back in clustering key (name) order, but sort explicitly for safety.
    records.sort_by(|a, b| a.0.cmp(&b.0));

    let applied_count = records.iter().filter(|(_, s, _)| s == "APPLIED").count();
    let failed_count = records.iter().filter(|(_, s, _)| s == "FAILED").count();

    println!("Migrations for keyspace '{keyspace}' (metadata: {metadata_keyspace}):\n");

    for (name, status, applied_at) in &records {
        let ts = applied_at
            .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
            .unwrap_or_else(|| "-".to_owned());
        println!("  {status:<10}  {name:<52}  {ts}");
    }

    println!("\n{applied_count} applied, {failed_count} failed.");

    if failed_count > 0 {
        process::exit(1);
    }
}

fn cmd_run(uri: &str, keyspace: &str, user: Option<&str>, password: Option<&str>, metadata_keyspace: &str, bin: &str, limit: Option<usize>) {
    let mut cmd = process::Command::new("cargo");
    cmd.args(["run", "--bin", bin, "--"]);

    cmd.env("SCYLLA_URI", uri);
    cmd.env("SCYLLA_KEYSPACE", keyspace);
    cmd.env("SCYLLA_METADATA_KEYSPACE", metadata_keyspace);

    if let Some(u) = user {
        cmd.env("SCYLLA_USER", u);
    }
    if let Some(p) = password {
        cmd.env("SCYLLA_PASSWORD", p);
    }
    if let Some(n) = limit {
        cmd.env("SCYLLA_MIGRATE_LIMIT", n.to_string());
    }

    let status = cmd.status().unwrap_or_else(|e| {
        eprintln!("Failed to run `cargo run --bin {bin}`: {e}");
        eprintln!(
            "Make sure your project has a binary named `{bin}` that calls scylla_rs_migrate::cli::run()"
        );
        process::exit(1);
    });

    if !status.success() {
        process::exit(status.code().unwrap_or(1));
    }
}

fn cmd_rollback(uri: &str, keyspace: &str, user: Option<&str>, password: Option<&str>, metadata_keyspace: &str, count: usize, bin: &str) {
    let mut cmd = process::Command::new("cargo");
    cmd.args(["run", "--bin", bin, "--"]);

    cmd.env("SCYLLA_URI", uri);
    cmd.env("SCYLLA_KEYSPACE", keyspace);
    cmd.env("SCYLLA_METADATA_KEYSPACE", metadata_keyspace);
    cmd.env("SCYLLA_ROLLBACK_COUNT", count.to_string());

    if let Some(u) = user {
        cmd.env("SCYLLA_USER", u);
    }
    if let Some(p) = password {
        cmd.env("SCYLLA_PASSWORD", p);
    }

    let status = cmd.status().unwrap_or_else(|e| {
        eprintln!("Failed to run `cargo run --bin {bin}`: {e}");
        eprintln!(
            "Make sure your project has a binary named `{bin}` that calls scylla_rs_migrate::cli::rollback()"
        );
        process::exit(1);
    });

    if !status.success() {
        process::exit(status.code().unwrap_or(1));
    }
}

async fn cmd_revalidate_all(
    uri: &str,
    keyspace: &str,
    user: Option<&str>,
    password: Option<&str>,
    metadata_keyspace: &str,
    path: &PathBuf,
) {
    let session = connect_session(uri, keyspace, user, password, metadata_keyspace).await;

    let entries = read_migration_entries(path);

    if entries.is_empty() {
        println!("No migration files found in {}.", path.display());
        return;
    }

    let mut revalidated = 0usize;
    let mut skipped = 0usize;

    for (tag, file_path) in &entries {
        let source = fs::read_to_string(file_path).unwrap_or_else(|e| {
            eprintln!("Failed to read {}: {e}", file_path.display());
            process::exit(1);
        });

        match scylla_rs_migrate::revalidate_migration(&session, keyspace, metadata_keyspace, &tag, &source).await {
            Ok(()) => {
                println!("  REVALIDATED  {tag}");
                revalidated += 1;
            }
            Err(scylla_rs_migrate::MigrationError::MigrationNotFound(_)) => {
                println!("  SKIPPED      {tag}  (not yet applied)");
                skipped += 1;
            }
            Err(e) => {
                eprintln!("Failed to revalidate '{tag}': {e}");
                process::exit(1);
            }
        }
    }

    println!("\n{revalidated} revalidated, {skipped} skipped.");
}

async fn cmd_revalidate(
    name: &str,
    uri: &str,
    keyspace: &str,
    user: Option<&str>,
    password: Option<&str>,
    metadata_keyspace: &str,
    path: &PathBuf,
) {
    let file_path = path.join(format!("{name}.rs"));
    let source = fs::read_to_string(&file_path).unwrap_or_else(|e| {
        eprintln!("Failed to read {}: {}", file_path.display(), e);
        process::exit(1);
    });

    let session = connect_session(uri, keyspace, user, password, metadata_keyspace).await;

    scylla_rs_migrate::revalidate_migration(&session, keyspace, metadata_keyspace, name, &source)
        .await
        .unwrap_or_else(|e| {
            eprintln!("Failed to revalidate '{name}': {e}");
            process::exit(1);
        });

    println!("Revalidated checksum for '{name}' in keyspace '{keyspace}'");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_module_in_sorted_order() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![v202411201530_create_users];\n";

        // When
        let result = update_explicit_mod_rs(content, "v202411201531_add_email").unwrap();

        // Then
        assert!(
            result.find("v202411201530_create_users").unwrap()
                < result.find("v202411201531_add_email").unwrap()
        );
    }

    #[test]
    fn inserts_between_existing_entries_by_sort_order() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![\n    v202411201530_create_foo,\n    v202411201532_create_baz,\n];\n";

        // When
        let result = update_explicit_mod_rs(content, "v202411201531_create_bar").unwrap();

        // Then
        let pos1 = result.find("v202411201530_create_foo").unwrap();
        let pos2 = result.find("v202411201531_create_bar").unwrap();
        let pos3 = result.find("v202411201532_create_baz").unwrap();
        assert!(pos1 < pos2 && pos2 < pos3);
    }

    #[test]
    fn inserts_into_empty_list() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![];\n";

        // When
        let result = update_explicit_mod_rs(content, "v202411201530_create_users").unwrap();

        // Then
        assert!(result.contains("v202411201530_create_users"));
    }

    #[test]
    fn renders_canonical_multiline_format() {
        // Given / When
        let idents = vec![
            "v202411201530_create_foo".to_owned(),
            "v202411201531_create_bar".to_owned(),
            "v202411201532_create_baz".to_owned(),
        ];
        let rendered = render_explicit_mod_rs(&idents);

        // Then
        assert_eq!(
            rendered,
            "scylla_rs_migrate::define_migrations![\n    v202411201530_create_foo,\n    v202411201531_create_bar,\n    v202411201532_create_baz,\n];\n"
        );
    }

    #[test]
    fn errors_on_duplicate_module() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![v202411201530_create_users];\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201530_create_users").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::AlreadyPresent(_)));
    }

    #[test]
    fn errors_on_discovery_mode() {
        // Given
        let content = "scylla_rs_migrate::define_migrations!(\"src/migrations\");\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201530_create_users").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::DiscoveryMode));
    }

    #[test]
    fn errors_on_no_invocation() {
        // Given
        let content = "// no macro here\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201530_create_users").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::NoInvocation));
    }

    #[test]
    fn errors_on_multiple_invocations() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![v202411201530_create_users];\nscylla_rs_migrate::define_migrations![v202411201531_add_email];\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201532_add_phone").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::MultipleInvocations(2)));
    }

    #[test]
    fn errors_on_malformed_arguments() {
        // Given: token stream contains a non-identifier token
        let content = "scylla_rs_migrate::define_migrations![v202411201530_create_users v202411201531_add_email];\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201532_add_phone").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::ParseArguments(_)));
    }

    #[test]
    fn module_name_from_stem_prefixes_digit_start() {
        // Given / When / Then
        assert_eq!(module_name_from_stem("20241120_create_users"), "_20241120_create_users");
    }

    #[test]
    fn module_name_from_stem_replaces_hyphens() {
        // Given / When / Then
        assert_eq!(module_name_from_stem("v202411201530-create-users"), "v202411201530_create_users");
    }

    #[test]
    fn module_name_from_stem_leaves_valid_ident_unchanged() {
        // Given / When / Then
        assert_eq!(module_name_from_stem("v202411201530_create_users"), "v202411201530_create_users");
    }

    #[test]
    fn cmd_add_creates_migration_file_with_up_and_down_stubs() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");

        // When
        cmd_add("create_users", &dir.path().to_path_buf());

        // Then
        let files: Vec<_> = fs::read_dir(dir.path())
            .expect("read_dir failed")
            .filter_map(|e| e.ok())
            .filter(|e| {
                let name = e.file_name().into_string().unwrap_or_default();
                name.ends_with("_create_users.rs") && name.starts_with('v')
            })
            .collect();
        assert_eq!(files.len(), 1, "expected exactly one migration file");
        let content = fs::read_to_string(files[0].path()).expect("read file failed");
        assert!(content.contains("pub async fn up("));
        assert!(content.contains("pub async fn down("));
    }

    #[test]
    fn cmd_add_updates_explicit_mod_rs_in_sorted_order() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");
        let mod_rs = dir.path().join("mod.rs");
        fs::write(&mod_rs, "scylla_rs_migrate::define_migrations![];\n").expect("write failed");

        // When
        cmd_add("create_users", &dir.path().to_path_buf());

        // Then
        let content = fs::read_to_string(&mod_rs).expect("read failed");
        assert!(content.contains("create_users"), "mod.rs should contain the new module name");
    }

    #[test]
    fn cmd_add_does_not_modify_mod_rs_in_discovery_mode() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");
        let mod_rs = dir.path().join("mod.rs");
        let original = "scylla_rs_migrate::define_migrations!(\"src/migrations\");\n";
        fs::write(&mod_rs, original).expect("write failed");

        // When
        cmd_add("create_users", &dir.path().to_path_buf());

        // Then
        let content = fs::read_to_string(&mod_rs).expect("read failed");
        assert_eq!(content, original, "mod.rs should not be modified in discovery mode");
    }

    #[test]
    fn cmd_add_does_not_create_mod_rs_when_absent() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");

        // When
        cmd_add("create_users", &dir.path().to_path_buf());

        // Then
        assert!(!dir.path().join("mod.rs").exists(), "mod.rs should not be created when absent");
    }

    #[test]
    fn cmd_add_does_not_modify_mod_rs_with_no_invocation() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");
        let mod_rs = dir.path().join("mod.rs");
        let original = "// no define_migrations! here\n";
        fs::write(&mod_rs, original).expect("write failed");

        // When
        cmd_add("create_users", &dir.path().to_path_buf());

        // Then
        let content = fs::read_to_string(&mod_rs).expect("read failed");
        assert_eq!(content, original, "mod.rs without define_migrations! should not be modified");
    }

    #[test]
    fn read_migration_entries_empty_dir_returns_empty() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");

        // When
        let entries = read_migration_entries(&dir.path().to_path_buf());

        // Then
        assert!(entries.is_empty());
    }

    #[test]
    fn read_migration_entries_sorts_entries_alphabetically() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");
        fs::write(dir.path().join("v003_c.rs"), "").expect("write failed");
        fs::write(dir.path().join("v001_a.rs"), "").expect("write failed");
        fs::write(dir.path().join("v002_b.rs"), "").expect("write failed");

        // When
        let entries = read_migration_entries(&dir.path().to_path_buf());

        // Then
        let tags: Vec<_> = entries.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(tags, ["v001_a", "v002_b", "v003_c"]);
    }

    #[test]
    fn read_migration_entries_excludes_reserved_filenames() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");
        fs::write(dir.path().join("mod.rs"), "").expect("write failed");
        fs::write(dir.path().join("lib.rs"), "").expect("write failed");
        fs::write(dir.path().join("main.rs"), "").expect("write failed");
        fs::write(dir.path().join("v001_keep.rs"), "").expect("write failed");

        // When
        let entries = read_migration_entries(&dir.path().to_path_buf());

        // Then
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "v001_keep");
    }

    #[test]
    fn read_migration_entries_excludes_non_rs_files() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");
        fs::write(dir.path().join("v001_migrate.rs"), "").expect("write failed");
        fs::write(dir.path().join("v002_data.sql"), "").expect("write failed");
        fs::write(dir.path().join("readme.txt"), "").expect("write failed");

        // When
        let entries = read_migration_entries(&dir.path().to_path_buf());

        // Then
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "v001_migrate");
    }
}
