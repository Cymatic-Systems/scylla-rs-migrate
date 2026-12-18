use scylla::client::session_builder::SessionBuilder;
use scylla_rs_migrate::Session;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use testcontainers::core::{ContainerPort, WaitFor};
use testcontainers::{GenericImage, ImageExt};
use testcontainers_modules::scylladb::ScyllaDB;

// Backend enum

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    ScyllaDB,
    Cassandra,
}

impl Backend {
    fn port_sync(self) -> u16 {
        match self {
            Backend::ScyllaDB => scylladb_port_sync(),
            Backend::Cassandra => cassandra_port_sync(),
        }
    }
}

// Container management

static SCYLLADB_PORT: OnceLock<u16> = OnceLock::new();
static SCYLLADB_SHUTDOWN_TX: OnceLock<Mutex<Option<std::sync::mpsc::Sender<()>>>> = OnceLock::new();
static SCYLLADB_THREAD: OnceLock<Mutex<Option<std::thread::JoinHandle<()>>>> = OnceLock::new();

static CASSANDRA_PORT: OnceLock<u16> = OnceLock::new();
static CASSANDRA_SHUTDOWN_TX: OnceLock<Mutex<Option<std::sync::mpsc::Sender<()>>>> = OnceLock::new();
static CASSANDRA_THREAD: OnceLock<Mutex<Option<std::thread::JoinHandle<()>>>> = OnceLock::new();

static ATEXIT_REGISTERED: OnceLock<()> = OnceLock::new();

extern "C" {
    // std already links against libc which exposes this symbol. Registers "func" as a callback
    // that gets called when the process exits.
    fn atexit(func: extern "C" fn()) -> i32;
}

extern "C" fn shutdown_all_containers() {
    for tx in [&SCYLLADB_SHUTDOWN_TX, &CASSANDRA_SHUTDOWN_TX] {
        if let Some(lock) = tx.get() {
            drop(lock.lock().ok().and_then(|mut g| g.take()));
        }
    }
    for thread in [&SCYLLADB_THREAD, &CASSANDRA_THREAD] {
        if let Some(lock) = thread.get() {
            if let Ok(mut guard) = lock.lock() {
                if let Some(handle) = guard.take() {
                    let _ = handle.join();
                }
            }
        }
    }
}

fn register_atexit() {
    ATEXIT_REGISTERED.get_or_init(|| {
        // SAFETY: `shutdown_all_containers` is a plain `extern "C" fn`. All shared state
        // it touches is OnceLock/Mutex-protected. `atexit` is called exactly once.
        unsafe { atexit(shutdown_all_containers) };
    });
}

// Note if you use Docker Desktop on Windows: ScyllaDB (Seastar) requires fs.aio-max-nr >= 86064.
// Docker Desktop on WSL2 defaults to 65536, which causes ScyllaDB to crash on startup.
// Fix: add the following to ~/.wslconfig and then run `wsl --shutdown` + restart Docker Desktop:
//   [wsl2]
//   kernelCommandLine = sysctl.fs.aio-max-nr=1048576
// You can check if the value is correct with: `docker run --rm alpine sysctl fs.aio-max-nr`
fn scylladb_port_sync() -> u16 {
    *SCYLLADB_PORT.get_or_init(|| {
        register_atexit();
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        SCYLLADB_SHUTDOWN_TX.set(Mutex::new(Some(shutdown_tx))).ok();

        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("Failed to build ScyllaDB container runtime");
            rt.block_on(async move {
                let container = testcontainers::runners::AsyncRunner::start(
                    ScyllaDB::default()
                        .with_startup_timeout(Duration::from_secs(300))
                        // Bind CQL to all interfaces so Docker's port mapping works,
                        // and broadcast 127.0.0.1 so the driver doesn't try to reconnect
                        // to the container's internal bridge IP after topology discovery.
                        .with_cmd(["--rpc-address", "0.0.0.0", "--broadcast-rpc-address", "127.0.0.1", "--smp", "1"]),
                )
                .await
                .expect("Failed to start ScyllaDB container");
                let port = container.get_host_port_ipv4(9042).await.expect("failed to get ScyllaDB port");
                port_tx.send(port).expect("port receiver dropped");
                tokio::task::spawn_blocking(move || { let _ = shutdown_rx.recv(); }).await.ok();
            });
        });

        SCYLLADB_THREAD.set(Mutex::new(Some(handle))).ok();
        port_rx.recv().expect("ScyllaDB container thread panicked")
    })
}

fn cassandra_port_sync() -> u16 {
    *CASSANDRA_PORT.get_or_init(|| {
        register_atexit();
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        CASSANDRA_SHUTDOWN_TX.set(Mutex::new(Some(shutdown_tx))).ok();

        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("Failed to build Cassandra container runtime");
            rt.block_on(async move {
                let container = testcontainers::runners::AsyncRunner::start(
                    GenericImage::new("cassandra", "4")
                        .with_exposed_port(ContainerPort::Tcp(9042))
                        .with_wait_for(WaitFor::message_on_stdout("Startup complete"))
                        .with_startup_timeout(Duration::from_secs(300))
                        // Reduce default 4 GB heap to speed up startup and lower memory pressure.
                        .with_env_var("MAX_HEAP_SIZE", "512M")
                        .with_env_var("HEAP_NEWSIZE", "100M")
                        // Cassandra advertises its internal Docker IP as broadcast_rpc_address.
                        // The scylla-rs driver follows this for topology reconnects, which fails
                        // from the host. Override to 127.0.0.1 so driver topology discovery uses
                        // the host-mapped port, same approach as ScyllaDB's --broadcast-rpc-address.
                        .with_env_var("CASSANDRA_RPC_ADDRESS", "0.0.0.0")
                        .with_env_var("CASSANDRA_BROADCAST_RPC_ADDRESS", "127.0.0.1"),
                )
                .await
                .expect("Failed to start Cassandra container");
                let port = container.get_host_port_ipv4(9042).await.expect("failed to get Cassandra port");
                port_tx.send(port).expect("port receiver dropped");
                tokio::task::spawn_blocking(move || { let _ = shutdown_rx.recv(); }).await.ok();
            });
        });

        CASSANDRA_THREAD.set(Mutex::new(Some(handle))).ok();
        port_rx.recv().expect("Cassandra container thread panicked")
    })
}

// Public helpers used directly in tests

fn session_builder_for(backend: Backend, port: u16) -> SessionBuilder {
    let mut builder = SessionBuilder::new()
        .known_node(format!("127.0.0.1:{port}"))
        .connection_timeout(Duration::from_secs(10));
    if backend == Backend::Cassandra {
        // In a single-node Cassandra container, schema agreement is instant but the driver's
        // 60s default schema_agreement_timeout makes each DDL call potentially block for a
        // minute. Disable auto-waiting; a single node will always be in agreement.
        builder = builder
            .auto_await_schema_agreement(false)
            .schema_agreement_timeout(Duration::from_secs(5));
    }
    builder
}

pub async fn bare_session_for(backend: Backend) -> Session {
    let port = tokio::task::spawn_blocking(move || backend.port_sync())
        .await
        .expect("container setup panicked");
    // Cassandra signals readiness before its CQL port fully processes requests. Probe with a
    // bounded attempt until the node responds or we time out.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let attempt = async {
            let inner = session_builder_for(backend, port).build().await.ok()?;
            let session = Session::new(inner);
            session
                .query_unpaged("SELECT release_version FROM system.local", &[])
                .await
                .ok()?;
            Some(session)
        };
        if let Some(session) = tokio::time::timeout(Duration::from_secs(15), attempt).await.ok().flatten() {
            return session;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("{backend:?} did not become ready within 120s");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

pub async fn prepared_session_for(backend: Backend) -> (Session, String) {
    let session = bare_session_for(backend).await;
    let ks = new_keyspace(&session).await;
    scylla_rs_migrate::metadata::setup::execute(&session, &ks, scylla_rs_migrate::METADATA_KEYSPACE)
        .await
        .expect("setup failed");
    (session, ks)
}

/// Creates a keyspace named `ks` with single-node replication.
#[allow(dead_code)] // not every test crate uses it
pub async fn create_keyspace(session: &Session, ks: &str) {
    session
        .query_unpaged(
            format!("CREATE KEYSPACE IF NOT EXISTS {ks} WITH replication = {{'class': 'SimpleStrategy', 'replication_factor': 1}}"),
            &[],
        )
        .await
        .expect("keyspace creation failed");
}

/// Creates a keyspace with a fresh name and returns the name.
pub async fn new_keyspace(session: &Session) -> String {
    let ks = fresh_keyspace();
    create_keyspace(session, &ks).await;
    ks
}

pub fn fresh_keyspace() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("integ_{}", &id[..8])
}

/// Returns a `host:port` URI for `backend` once the node accepts CQL connections, for
/// APIs that open their own session (e.g. `cli::run`).
#[allow(dead_code)] // not every test crate uses it
pub async fn uri_for(backend: Backend) -> String {
    drop(bare_session_for(backend).await);
    let port = tokio::task::spawn_blocking(move || backend.port_sync())
        .await
        .expect("container setup panicked");
    format!("127.0.0.1:{port}")
}
