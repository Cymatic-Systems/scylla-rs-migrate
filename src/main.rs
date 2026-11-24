use chrono::Local;
use clap::{Parser, Subcommand};
use std::{fs, path::PathBuf, process};

#[derive(Parser)]
#[command(name = "scylla-rs-migrate", version, about = "ScyllaDB / Cassandra migration tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Scaffold a new Rust migration file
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

        /// Name of the cargo binary to run (default: `migrate`)
        #[arg(long, default_value = "migrate")]
        bin: String,
    },
}

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Command::Add { name, path } => cmd_add(&name, &path),
        Command::Run { uri, keyspace, user, password, bin } => {
            cmd_run(&uri, &keyspace, user.as_deref(), password.as_deref(), &bin)
        }
    }
}

fn cmd_add(name: &str, path: &PathBuf) {
    fs::create_dir_all(path).unwrap_or_else(|e| {
        eprintln!("Failed to create directory {}: {}", path.display(), e);
        process::exit(1);
    });

    let timestamp = Local::now().format("%Y%m%d%H%M%S");
    let filename = format!("{timestamp}_{name}.rs");
    let file_path = path.join(&filename);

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

    fs::write(&file_path, template).unwrap_or_else(|e| {
        eprintln!("Failed to write {}: {}", file_path.display(), e);
        process::exit(1);
    });

    println!("Created {}", file_path.display());
}

fn cmd_run(uri: &str, keyspace: &str, user: Option<&str>, password: Option<&str>, bin: &str) {
    let mut cmd = process::Command::new("cargo");
    cmd.args(["run", "--bin", bin, "--"]);

    cmd.env("SCYLLA_URI", uri);
    cmd.env("SCYLLA_KEYSPACE", keyspace);

    if let Some(u) = user {
        cmd.env("SCYLLA_USER", u);
    }
    if let Some(p) = password {
        cmd.env("SCYLLA_PASSWORD", p);
    }

    let status = cmd.status().unwrap_or_else(|e| {
        eprintln!("Failed to run `cargo run --bin {bin}`: {e}");
        eprintln!("Make sure your project has a binary named `{bin}` that calls scylla_rs_migrate::cli::run()");
        process::exit(1);
    });

    if !status.success() {
        process::exit(status.code().unwrap_or(1));
    }
}
