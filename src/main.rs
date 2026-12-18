use chrono::Utc;
use clap::{Parser, Subcommand, ValueEnum};
use scylla_rs_migrate::cli;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::{fs, process};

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
        /// Migration name, e.g. `create_users` (lowercase letters, digits and `_`)
        name: String,
        /// Directory to create the file in (default: `src/migrations`)
        #[arg(long, default_value = "src/migrations")]
        path: PathBuf,
    },
    /// Run pending migrations (requires a migration binary in the current project)
    Run {
        #[command(flatten)]
        config: cli::Config,

        /// Name of the cargo binary to run (default: `migrate`)
        #[arg(long, default_value = "migrate")]
        bin: String,

        /// Apply at most N pending migrations instead of all. Passed to the migration binary
        /// as `SCYLLA_MIGRATE_LIMIT`, which `cli::dispatch` reads.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Roll back the last N applied migrations (requires a migration binary in the current project)
    Rollback {
        #[command(flatten)]
        config: cli::Config,

        /// Number of migrations to roll back (default: 1). Passed to the migration binary
        /// as `SCYLLA_ROLLBACK_COUNT`, which `cli::dispatch` reads.
        #[arg(long, default_value = "1")]
        count: usize,

        /// Name of the cargo binary to run (default: `migrate`)
        #[arg(long, default_value = "migrate")]
        bin: String,
    },
    /// Mark existing migrations as applied without running their `up` functions
    Baseline {
        #[command(flatten)]
        config: cli::Config,

        /// Directory containing the migration source files (default: `src/migrations`)
        #[arg(long, default_value = "src/migrations")]
        path: PathBuf,

        /// Baseline every migration up to and including this one. Required when the
        /// directory holds more than one migration.
        #[arg(long)]
        to: Option<String>,
    },
    /// Show applied and failed migrations recorded in the database
    Status {
        #[command(flatten)]
        config: cli::Config,
    },
    /// Accept the current schema after a change made outside the migration system
    AcceptSchema {
        #[command(flatten)]
        config: cli::Config,
    },
    /// Update stored checksums for all applied migrations in a directory
    RevalidateAll {
        #[command(flatten)]
        config: cli::Config,

        /// Directory containing the migration source files (default: `src/migrations`)
        #[arg(long, default_value = "src/migrations")]
        path: PathBuf,
    },
    /// Update the stored checksum for a migration whose source was intentionally changed
    Revalidate {
        /// Name of the migration to revalidate, e.g. `v20241120153000_create_users`
        name: String,

        #[command(flatten)]
        config: cli::Config,

        /// Directory containing the migration source files (default: `src/migrations`)
        #[arg(long, default_value = "src/migrations")]
        path: PathBuf,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    match cli.command {
        Command::Add { name, path } => match cmd_add(&name, &path) {
            Ok(_) => {}
            Err(message) => fail(&message),
        },
        Command::Run { config, bin, limit } => {
            let mut cmd = binary_command(&config, &bin);
            if let Some(n) = limit {
                cmd.env(cli::MIGRATE_LIMIT_ENV, n.to_string());
            }
            run_binary(cmd, &bin);
        }
        Command::Rollback { config, count, bin } => {
            let mut cmd = binary_command(&config, &bin);
            cmd.env(cli::ROLLBACK_COUNT_ENV, count.to_string());
            run_binary(cmd, &bin);
        }
        Command::Baseline { config, path, to } => cmd_baseline(&config, &path, to.as_deref()).await,
        Command::Status { config } => cmd_status(&config).await,
        Command::AcceptSchema { config } => cmd_accept_schema(&config).await,
        Command::RevalidateAll { config, path } => cmd_revalidate_all(&config, &path).await,
        Command::Revalidate { name, config, path } => cmd_revalidate(&name, &config, &path).await,
    }
}

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    process::exit(1);
}

enum ModRsAction {
    Update(String),
    PrintDiscoveryNote,
    Nothing,
}

/// Checks that `name` is usable as the descriptive part of a migration file name.
fn validate_migration_name(name: &str) -> Result<(), String> {
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
        Ok(())
    } else {
        Err(format!(
            "invalid migration name '{name}': use only lowercase letters, digits and underscores"
        ))
    }
}

/// Creates a migration file named `v{UTC timestamp}_{name}.rs` in `path` and registers it in
/// an explicit-mode `mod.rs`. Returns the created file's path.
///
/// Never overwrites an existing file, and leaves the filesystem untouched on error.
fn cmd_add(name: &str, path: &Path) -> Result<PathBuf, String> {
    validate_migration_name(name)?;
    fs::create_dir_all(path).map_err(|e| format!("Failed to create directory {}: {e}", path.display()))?;

    let timestamp = Utc::now().format("%Y%m%d%H%M%S");
    let stem = format!("v{timestamp}_{name}");
    let file_path = path.join(format!("{stem}.rs"));
    let module_name = module_name_from_stem(&stem);
    let mod_rs_path = path.join("mod.rs");

    let mod_rs_action = if mod_rs_path.exists() {
        let content = fs::read_to_string(&mod_rs_path)
            .map_err(|e| format!("Failed to read {}: {e}", mod_rs_path.display()))?;
        match update_explicit_mod_rs(&content, &module_name) {
            Ok(updated) => ModRsAction::Update(updated),
            Err(ModRsUpdateError::DiscoveryMode) => ModRsAction::PrintDiscoveryNote,
            Err(ModRsUpdateError::NoInvocation) => ModRsAction::Nothing,
            Err(e) => return Err(format!("Failed to update {}: {e}", mod_rs_path.display())),
        }
    } else {
        ModRsAction::Nothing
    };

    let template = r"use scylla_rs_migrate::{MigrationError, Session};

pub async fn up(_session: &Session) -> Result<(), MigrationError> {
    Ok(())
}

pub async fn down(_session: &Session) -> Result<(), MigrationError> {
    Ok(())
}
";

    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file_path)
        .map_err(|e| format!("Failed to create {}: {e}", file_path.display()))?;
    file.write_all(template.as_bytes())
        .map_err(|e| format!("Failed to write {}: {e}", file_path.display()))?;
    println!("Created {}", file_path.display());

    match mod_rs_action {
        ModRsAction::Update(updated) => {
            fs::write(&mod_rs_path, updated)
                .map_err(|e| format!("Failed to write {}: {e}", mod_rs_path.display()))?;
            println!("Updated {} (added {module_name})", mod_rs_path.display());
        }
        ModRsAction::PrintDiscoveryNote => println!(
            "Note: {} uses discovery mode; {stem}.rs will be picked up on the next clean build",
            mod_rs_path.display()
        ),
        ModRsAction::Nothing => {}
    }
    Ok(file_path)
}

/// Builds `cargo run --bin {bin}` with the connection settings passed as the environment
/// variables `cli::Config` reads.
fn binary_command(config: &cli::Config, bin: &str) -> process::Command {
    let mut cmd = process::Command::new("cargo");
    cmd.args(["run", "--bin", bin, "--"]);
    cmd.env("SCYLLA_URI", &config.uri);
    cmd.env("SCYLLA_KEYSPACE", &config.keyspace);
    cmd.env("SCYLLA_METADATA_KEYSPACE", &config.metadata_keyspace);
    cmd.env("SCYLLA_LOCK_TIMEOUT_SECS", config.lock_timeout_secs.to_string());
    if let Some(level) = config.metadata_consistency.to_possible_value() {
        cmd.env("SCYLLA_METADATA_CONSISTENCY", level.get_name());
    }
    if let Some(u) = &config.user {
        cmd.env("SCYLLA_USER", u);
    }
    if let Some(p) = &config.password {
        cmd.env("SCYLLA_PASSWORD", p);
    }
    cmd
}

fn run_binary(mut cmd: process::Command, bin: &str) {
    let status = cmd.status().unwrap_or_else(|e| {
        fail(&format!(
            "Failed to run `cargo run --bin {bin}`: {e}\n\
             Make sure your project has a binary named `{bin}` that calls scylla_rs_migrate::cli::dispatch()"
        ))
    });
    if !status.success() {
        process::exit(status.code().unwrap_or(1));
    }
}

async fn connect_session(config: &cli::Config) -> scylla_rs_migrate::Session {
    cli::connect(config)
        .await
        .unwrap_or_else(|e| fail(&format!("Failed to connect to {}: {e}", config.uri)))
}

fn read_migration_entries(path: &Path) -> Vec<(String, PathBuf)> {
    let mut entries: Vec<(String, PathBuf)> = fs::read_dir(path)
        .unwrap_or_else(|e| fail(&format!("Failed to read directory {}: {e}", path.display())))
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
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

    let existing = syn::parse::Parser::parse2(
        syn::punctuated::Punctuated::<syn::Ident, syn::Token![,]>::parse_terminated,
        tokens,
    )
    .map_err(|e| ModRsUpdateError::ParseArguments(e.to_string()))?;

    let mut idents: Vec<String> = existing.iter().map(ToString::to_string).collect();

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

/// Picks the migrations `baseline` records: every entry up to and including `to`.
///
/// Without `to`, only a directory holding a single migration is accepted, so that
/// baselining never silently marks newer, unapplied migrations as applied.
fn select_baseline_entries(
    entries: Vec<(String, PathBuf)>,
    to: Option<&str>,
) -> Result<Vec<(String, PathBuf)>, String> {
    match to {
        Some(to) => {
            let Some(position) = entries.iter().position(|(tag, _)| tag == to) else {
                return Err(format!("no migration named '{to}' found"));
            };
            let mut entries = entries;
            entries.truncate(position + 1);
            Ok(entries)
        }
        None if entries.len() > 1 => Err(format!(
            "found {} migrations; pass --to <name> to choose the last one that already matches the database \
             (the latest is '{}')",
            entries.len(),
            entries.last().map_or("", |(tag, _)| tag.as_str())
        )),
        None => Ok(entries),
    }
}

async fn cmd_baseline(config: &cli::Config, path: &Path, to: Option<&str>) {
    let entries = read_migration_entries(path);
    if entries.is_empty() {
        println!("No migration files found in {}.", path.display());
        return;
    }
    let entries = select_baseline_entries(entries, to).unwrap_or_else(|message| fail(&message));

    let session = connect_session(config).await;
    let (keyspace, metadata_keyspace) = (config.keyspace.as_str(), config.metadata_keyspace.as_str());
    scylla_rs_migrate::metadata::setup::execute(&session, keyspace, metadata_keyspace)
        .await
        .unwrap_or_else(|e| fail(&format!("Failed to set up metadata tables: {e}")));

    let mut baselined = 0usize;
    let mut skipped = 0usize;

    for (tag, file_path) in &entries {
        let source = fs::read_to_string(file_path)
            .unwrap_or_else(|e| fail(&format!("Failed to read {}: {e}", file_path.display())));

        let already_recorded =
            scylla_rs_migrate::metadata::common::fetch_migration_state(&session, keyspace, metadata_keyspace, tag)
                .await
                .unwrap_or_else(|e| fail(&format!("Failed to query state for '{tag}': {e}")))
                .is_some();

        if already_recorded {
            println!("  SKIPPED    {tag}  (already recorded)");
            skipped += 1;
            continue;
        }

        scylla_rs_migrate::baseline_migration(&session, keyspace, metadata_keyspace, tag, &source)
            .await
            .unwrap_or_else(|e| fail(&format!("Failed to baseline '{tag}': {e}")));

        println!("  BASELINED  {tag}");
        baselined += 1;
    }

    println!("\n{baselined} baselined, {skipped} skipped.");
}

async fn cmd_status(config: &cli::Config) {
    let session = connect_session(config).await;
    let (keyspace, metadata_keyspace) = (config.keyspace.as_str(), config.metadata_keyspace.as_str());

    let prepared = session
        .prepare(format!("SELECT name, status, applied_at FROM {metadata_keyspace}.migrations WHERE ks = ?"))
        .await
        .unwrap_or_else(|e| {
            fail(&format!(
                "Failed to prepare status query: {e}\nHas `migrate` been run at least once against this keyspace?"
            ))
        });

    let result = session
        .execute(&prepared, (keyspace,))
        .await
        .unwrap_or_else(|e| fail(&format!("Failed to query migration records: {e}")));

    let rows_result = result
        .into_rows_result()
        .unwrap_or_else(|e| fail(&format!("Failed to read query results: {e}")));

    let mut records: Vec<(String, String, Option<chrono::DateTime<Utc>>)> = rows_result
        .rows::<(String, Option<String>, Option<chrono::DateTime<Utc>>)>()
        .unwrap_or_else(|e| fail(&format!("Failed to deserialize migration records: {e}")))
        .map(|row| {
            let (name, status, applied_at) =
                row.unwrap_or_else(|e| fail(&format!("Failed to deserialize a migration record: {e}")));
            (name, status.unwrap_or_else(|| "UNKNOWN".to_owned()), applied_at)
        })
        .collect();

    if records.is_empty() {
        println!("No migrations recorded for keyspace '{keyspace}'.");
        return;
    }

    records.sort_by(|a, b| a.0.cmp(&b.0));

    let applied_count = records.iter().filter(|(_, s, _)| s == "APPLIED").count();
    let failed_count = records.iter().filter(|(_, s, _)| s == "FAILED").count();

    println!("Migrations for keyspace '{keyspace}' (metadata: {metadata_keyspace}):\n");

    for (name, status, applied_at) in &records {
        let ts = applied_at.map_or_else(|| "-".to_owned(), |dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string());
        println!("  {status:<10}  {name:<52}  {ts}");
    }

    println!("\n{applied_count} applied, {failed_count} failed.");

    if failed_count > 0 {
        process::exit(1);
    }
}

async fn cmd_accept_schema(config: &cli::Config) {
    let session = connect_session(config).await;
    let differences = scylla_rs_migrate::accept_current_schema(
        &session,
        &config.keyspace,
        config.lock_timeout_secs,
        &config.metadata_keyspace,
    )
    .await
    .unwrap_or_else(|e| fail(&format!("Failed to accept the current schema: {e}")));

    if differences.is_empty() {
        println!("Schema of keyspace '{}' already matches the stored version.", config.keyspace);
    } else {
        println!("Accepted the current schema of keyspace '{}':", config.keyspace);
        for difference in &differences {
            println!("  {difference}");
        }
    }
}

async fn cmd_revalidate_all(config: &cli::Config, path: &Path) {
    let entries = read_migration_entries(path);
    if entries.is_empty() {
        println!("No migration files found in {}.", path.display());
        return;
    }

    let session = connect_session(config).await;
    let mut revalidated = 0usize;
    let mut skipped = 0usize;

    for (tag, file_path) in &entries {
        let source = fs::read_to_string(file_path)
            .unwrap_or_else(|e| fail(&format!("Failed to read {}: {e}", file_path.display())));

        match scylla_rs_migrate::revalidate_migration(&session, &config.keyspace, &config.metadata_keyspace, tag, &source)
            .await
        {
            Ok(()) => {
                println!("  REVALIDATED  {tag}");
                revalidated += 1;
            }
            Err(scylla_rs_migrate::MigrationError::MigrationNotFound(_)) => {
                println!("  SKIPPED      {tag}  (not yet applied)");
                skipped += 1;
            }
            Err(e) => fail(&format!("Failed to revalidate '{tag}': {e}")),
        }
    }

    println!("\n{revalidated} revalidated, {skipped} skipped.");
}

async fn cmd_revalidate(name: &str, config: &cli::Config, path: &Path) {
    let file_path = path.join(format!("{name}.rs"));
    let source = fs::read_to_string(&file_path)
        .unwrap_or_else(|e| fail(&format!("Failed to read {}: {e}", file_path.display())));

    let session = connect_session(config).await;
    scylla_rs_migrate::revalidate_migration(&session, &config.keyspace, &config.metadata_keyspace, name, &source)
        .await
        .unwrap_or_else(|e| fail(&format!("Failed to revalidate '{name}': {e}")));

    println!("Revalidated checksum for '{name}' in keyspace '{}'", config.keyspace);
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
        // Given
        let idents = vec![
            "v202411201530_create_foo".to_owned(),
            "v202411201531_create_bar".to_owned(),
            "v202411201532_create_baz".to_owned(),
        ];

        // When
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
        // Given
        let content = "scylla_rs_migrate::define_migrations![v202411201530_create_users v202411201531_add_email];\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201532_add_phone").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::ParseArguments(_)));
    }

    #[test]
    fn module_name_from_stem_prefixes_digit_start() {
        // Given
        let stem = "20241120_create_users";

        // When
        let module_name = module_name_from_stem(stem);

        // Then
        assert_eq!(module_name, "_20241120_create_users");
    }

    #[test]
    fn module_name_from_stem_replaces_hyphens() {
        // Given
        let stem = "v202411201530-create-users";

        // When
        let module_name = module_name_from_stem(stem);

        // Then
        assert_eq!(module_name, "v202411201530_create_users");
    }

    #[test]
    fn module_name_from_stem_leaves_valid_ident_unchanged() {
        // Given
        let stem = "v202411201530_create_users";

        // When
        let module_name = module_name_from_stem(stem);

        // Then
        assert_eq!(module_name, "v202411201530_create_users");
    }

    #[test]
    fn cmd_add_creates_migration_file_with_up_and_down_stubs() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");

        // When
        cmd_add("create_users", dir.path()).expect("migration created");

        // Then
        let files: Vec<_> = fs::read_dir(dir.path())
            .expect("read_dir failed")
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name().into_string().unwrap_or_default();
                name.ends_with("_create_users.rs") && name.starts_with('v') && name.len() == "v20241120153000_create_users.rs".len()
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
        cmd_add("create_users", dir.path()).expect("migration created");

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
        cmd_add("create_users", dir.path()).expect("migration created");

        // Then
        let content = fs::read_to_string(&mod_rs).expect("read failed");
        assert_eq!(content, original, "mod.rs should not be modified in discovery mode");
    }

    #[test]
    fn cmd_add_does_not_create_mod_rs_when_absent() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");

        // When
        cmd_add("create_users", dir.path()).expect("migration created");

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
        cmd_add("create_users", dir.path()).expect("migration created");

        // Then
        let content = fs::read_to_string(&mod_rs).expect("read failed");
        assert_eq!(content, original, "mod.rs without define_migrations! should not be modified");
    }

    #[test]
    fn read_migration_entries_empty_dir_returns_empty() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");

        // When
        let entries = read_migration_entries(dir.path());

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
        let entries = read_migration_entries(dir.path());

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
        let entries = read_migration_entries(dir.path());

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
        let entries = read_migration_entries(dir.path());

        // Then
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "v001_migrate");
    }

    #[test]
    fn cmd_add_rejects_invalid_names_without_touching_the_filesystem() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");
        let names = ["", "CreateUsers", "create-users", "create users", "../escape", "café"];

        // When
        let results: Vec<_> = names.iter().map(|name| cmd_add(name, dir.path())).collect();

        // Then
        assert!(results.iter().all(Result::is_err), "{results:?}");
        assert_eq!(fs::read_dir(dir.path()).expect("read_dir failed").count(), 0);
    }

    #[test]
    fn cmd_add_never_overwrites_an_existing_file() {
        // Given
        let dir = tempfile::tempdir().expect("failed to create tempdir");
        let first = cmd_add("create_users", dir.path()).expect("migration created");
        fs::write(&first, "edited").expect("write failed");

        // When
        let second = cmd_add("create_users", dir.path());

        // Then
        assert!(second.is_err() || second.as_ref().is_ok_and(|p| *p != first));
        assert_eq!(fs::read_to_string(&first).expect("read failed"), "edited");
    }

    fn baseline_entries(tags: &[&str]) -> Vec<(String, PathBuf)> {
        tags.iter().map(|t| ((*t).to_owned(), PathBuf::from(format!("{t}.rs")))).collect()
    }

    fn tags(entries: &[(String, PathBuf)]) -> Vec<&str> {
        entries.iter().map(|(t, _)| t.as_str()).collect()
    }

    #[test]
    fn baseline_selects_entries_up_to_and_including_target() {
        // Given
        let entries = baseline_entries(&["v1_a", "v2_b", "v3_c"]);

        // When
        let selected = select_baseline_entries(entries, Some("v2_b")).expect("valid target");

        // Then
        assert_eq!(tags(&selected), ["v1_a", "v2_b"]);
    }

    #[test]
    fn baseline_rejects_unknown_target() {
        // Given
        let entries = baseline_entries(&["v1_a", "v2_b"]);

        // When
        let result = select_baseline_entries(entries, Some("v9_z"));

        // Then
        assert!(matches!(result, Err(message) if message.contains("v9_z")));
    }

    #[test]
    fn baseline_requires_target_for_several_migrations() {
        // Given
        let entries = baseline_entries(&["v1_a", "v2_b"]);

        // When
        let result = select_baseline_entries(entries, None);

        // Then
        assert!(matches!(result, Err(message) if message.contains("--to") && message.contains("v2_b")));
    }

    #[test]
    fn baseline_accepts_single_migration_without_target() {
        // Given
        let entries = baseline_entries(&["v1_a"]);

        // When
        let selected = select_baseline_entries(entries, None).expect("single migration");

        // Then
        assert_eq!(tags(&selected), ["v1_a"]);
    }

    #[test]
    fn connection_flags_are_shared_by_every_database_subcommand() {
        // Given
        let commands = ["run", "rollback", "baseline", "status", "accept-schema", "revalidate-all"];

        // When
        let parsed: Vec<_> = commands
            .iter()
            .map(|c| {
                Cli::try_parse_from([
                    "scylla-rs-migrate", c, "--keyspace", "app", "--metadata-consistency", "local-quorum",
                    "--lock-timeout-secs", "60",
                ])
            })
            .collect();

        // Then
        assert!(parsed.iter().all(Result::is_ok), "{:?}", parsed.iter().filter_map(|r| r.as_ref().err()).collect::<Vec<_>>());
    }
}
