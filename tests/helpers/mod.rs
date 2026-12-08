use rstest::fixture;
use scylla::client::session_builder::SessionBuilder;
use scylla_rs_migrate::Session;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use testcontainers::ImageExt;
use testcontainers_modules::scylladb::ScyllaDB;

extern "C" {
    // std already links against libc which exposes this symbol. Registers "func" as a callback
    // that gets called when the process exits.
    fn atexit(func: extern "C" fn()) -> i32;
}

static CONTAINER_PORT: OnceLock<u16> = OnceLock::new();
static SHUTDOWN_TX: OnceLock<Mutex<Option<std::sync::mpsc::Sender<()>>>> = OnceLock::new();
static CONTAINER_THREAD: OnceLock<Mutex<Option<std::thread::JoinHandle<()>>>> = OnceLock::new();

// Note if you use Docker Desktop on Windows: ScyllaDB (Seastar) requires fs.aio-max-nr >= 86064.
// Docker Desktop on WSL2 defaults to 65536, which causes ScyllaDB to crash on startup.
// Fix: add the following to ~/.wslconfig and then run `wsl --shutdown` + restart Docker Desktop:
//   [wsl2]
//   kernelCommandLine = sysctl.fs.aio-max-nr=1048576
// You can check if the value is correct with: `docker run --rm alpine sysctl fs.aio-max-nr`

extern "C" fn shutdown_container() {
    // Drop the sender: the receiver in the background thread returns Err, unblocking it
    // so the container falls out of scope and testcontainers stops it via async_drop.
    if let Some(lock) = SHUTDOWN_TX.get() {
        drop(lock.lock().ok().and_then(|mut g| g.take()));
    }
    // Wait for the container to actually be stopped before the process exits.
    if let Some(lock) = CONTAINER_THREAD.get() {
        if let Ok(mut guard) = lock.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

fn container_port_sync() -> u16 {
    *CONTAINER_PORT.get_or_init(|| {
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();

        SHUTDOWN_TX.set(Mutex::new(Some(shutdown_tx))).ok();

        // SAFETY: `shutdown_container` is a plain `extern "C" fn` with no parameters.
        // All shared state it touches (SHUTDOWN_TX, CONTAINER_THREAD) is OnceLock/Mutex-protected.
        // `atexit` is called exactly once, inside `OnceLock::get_or_init`.
        unsafe { atexit(shutdown_container) };

        // Spawn a background thread that owns both the runtime and the container.
        // The runtime must stay alive for the duration of the process because
        // testcontainers' internal tasks run on it.
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("Failed to build container runtime");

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

                let port = container.get_host_port_ipv4(9042).await.expect("failed to get ScyllaDB host port");
                port_tx.send(port).expect("port receiver dropped before container was ready");

                // Block until the atexit handler drops the sender, then let `container` drop.
                tokio::task::spawn_blocking(move || { let _ = shutdown_rx.recv(); })
                    .await
                    .ok();
            });
        });

        CONTAINER_THREAD.set(Mutex::new(Some(handle))).ok();

        port_rx.recv().expect("Container thread panicked before sending port")
    })
}

async fn container_port() -> u16 {
    tokio::task::spawn_blocking(container_port_sync).await.expect("container setup panicked")
}

async fn connect() -> Session {
    let port = container_port().await;
    let inner = SessionBuilder::new()
        .known_node(format!("127.0.0.1:{}", port))
        .build()
        .await
        .expect("Failed to connect to ScyllaDB");
    Session::new(inner)
}

/// Fixture: a connected session with no keyspace setup applied.
#[fixture]
pub async fn bare_session() -> Session {
    connect().await
}

/// Fixture: a connected session with a unique keyspace already set up via `setup::execute`.
#[fixture]
pub async fn prepared_session() -> (Session, String) {
    let ks = fresh_keyspace();
    let session = connect().await;
    scylla_rs_migrate::metadata::setup::execute(&session, &ks, scylla_rs_migrate::METADATA_KEYSPACE)
        .await
        .expect("setup failed");
    (session, ks)
}

/// Fixture: a unique keyspace name (not yet created in the database).
#[fixture]
pub fn fresh_keyspace() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("integ_{}", &id[..8])
}
