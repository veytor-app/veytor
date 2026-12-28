//! A proxy in front of PostgreSQL, for the tests that lose the database.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ats_core::testing::TestDatabase;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::DONE_WAIT as WAIT;

/// A proxy in front of PostgreSQL that can cut every connection and refuse new ones. It runs on
/// its own threads, so a test can cut the database before any spawned worker is polled.
pub struct Proxy {
    directory: PathBuf,
    state: Arc<Mutex<ProxyState>>,
    /// The time of each refused connection.
    pub refused: mpsc::UnboundedReceiver<Instant>,
}

#[derive(Default)]
struct ProxyState {
    down: bool,
    open: Vec<Stream>,
    /// While set, a connection that releases an advisory lock goes silent, and is reported here.
    stalls: Option<mpsc::UnboundedSender<()>>,
}

/// Either kind of connection to PostgreSQL.
enum Stream {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl Stream {
    fn upstream(options: &PgConnectOptions) -> Self {
        let port = options.get_port();
        let directory = options.get_socket().cloned().or_else(|| {
            options
                .get_host()
                .starts_with('/')
                .then(|| PathBuf::from(options.get_host()))
        });
        match directory {
            Some(directory) => Self::Unix(
                UnixStream::connect(directory.join(format!(".s.PGSQL.{port}")))
                    .expect("connect upstream"),
            ),
            None => {
                Self::Tcp(TcpStream::connect((options.get_host(), port)).expect("connect upstream"))
            }
        }
    }

    fn try_clone(&self) -> Self {
        match self {
            Self::Tcp(stream) => Self::Tcp(stream.try_clone().expect("clone")),
            Self::Unix(stream) => Self::Unix(stream.try_clone().expect("clone")),
        }
    }

    fn close(&self) {
        let _ = match self {
            Self::Tcp(stream) => stream.shutdown(Shutdown::Both),
            Self::Unix(stream) => stream.shutdown(Shutdown::Both),
        };
    }
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.read(buffer),
            Self::Unix(stream) => stream.read(buffer),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.write(buffer),
            Self::Unix(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Proxy {
    const PORT: u16 = 5432;

    pub fn start(upstream: PgConnectOptions) -> Self {
        let directory =
            std::env::temp_dir().join(format!("proxy-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&directory).expect("proxy directory");
        let listener = UnixListener::bind(directory.join(format!(".s.PGSQL.{}", Self::PORT)))
            .expect("bind the proxy");
        let state = Arc::new(Mutex::new(ProxyState::default()));
        let (refuse, refused) = mpsc::unbounded_channel();
        let shared = state.clone();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let mut client = Stream::Unix(client.expect("accept"));
                let mut state = shared.lock().expect("proxy state");
                if state.down {
                    drop(state);
                    let at = Instant::now();
                    refuse_connection(&mut client);
                    let _ = refuse.send(at);
                    continue;
                }
                let server = Stream::upstream(&upstream);
                state.open.push(client.try_clone());
                state.open.push(server.try_clone());
                let silent = Arc::new(AtomicBool::new(false));
                pipe_to_server(
                    client.try_clone(),
                    server.try_clone(),
                    silent.clone(),
                    shared.clone(),
                );
                pipe_to_client(server, client, silent);
            }
        });
        Self {
            directory,
            state,
            refused,
        }
    }

    /// A pool that reaches `db` through the proxy.
    pub fn pool(&self, db: &TestDatabase) -> PgPool {
        let options = db
            .connect_options()
            .socket(&self.directory)
            .port(Self::PORT)
            .ssl_mode(PgSslMode::Disable);
        PgPoolOptions::new()
            .max_connections(5)
            .connect_lazy_with(options)
    }

    pub fn cut(&self) {
        let mut state = self.state.lock().expect("proxy state");
        state.down = true;
        for stream in state.open.drain(..) {
            stream.close();
        }
    }

    /// Refuses new connections from now on, and leaves the open ones as they are.
    pub fn refuse(&self) {
        self.state.lock().expect("proxy state").down = true;
    }

    pub fn accept(&self) {
        self.state.lock().expect("proxy state").down = false;
    }

    /// From now on, a connection that releases an advisory lock carries nothing more in either
    /// direction, and stays open until the client closes it.
    pub fn stall_releases(&self) -> mpsc::UnboundedReceiver<()> {
        let (stalled, reported) = mpsc::unbounded_channel();
        self.state.lock().expect("proxy state").stalls = Some(stalled);
        reported
    }

    pub fn answer_releases(&self) {
        self.state.lock().expect("proxy state").stalls = None;
    }

    pub async fn restore_after_refusing(&mut self, connections: usize) {
        for _ in 0..connections {
            tokio::time::timeout(WAIT, self.refused.recv())
                .await
                .expect("the workers try to connect")
                .expect("proxy thread");
        }
        self.state.lock().expect("proxy state").down = false;
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn pipe_to_server(
    mut from: Stream,
    mut to: Stream,
    silent: Arc<AtomicBool>,
    state: Arc<Mutex<ProxyState>>,
) {
    std::thread::spawn(move || {
        let mut buffer = [0; 8192];
        while let Ok(read @ 1..) = from.read(&mut buffer) {
            let bytes = &buffer[..read];
            let release = b"pg_advisory_unlock";
            if bytes.windows(release.len()).any(|window| window == release)
                && let Some(stalls) = &state.lock().expect("proxy state").stalls
                && !silent.swap(true, Ordering::SeqCst)
            {
                let _ = stalls.send(());
            }
            if !silent.load(Ordering::SeqCst) && to.write_all(bytes).is_err() {
                break;
            }
        }
        to.close();
    });
}

fn pipe_to_client(mut from: Stream, mut to: Stream, silent: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut buffer = [0; 8192];
        while let Ok(read @ 1..) = from.read(&mut buffer) {
            if !silent.load(Ordering::SeqCst) && to.write_all(&buffer[..read]).is_err() {
                break;
            }
        }
        to.close();
    });
}

/// Answers the startup message with a fatal error that SQLx does not retry.
fn refuse_connection(client: &mut Stream) {
    let mut startup = [0; 1024];
    let _ = client.read(&mut startup);
    let fields = b"SFATAL\0VFATAL\0C28000\0Mrefused by the test proxy\0\0";
    let length = u32::try_from(fields.len() + 4).expect("short message");
    let mut reply = vec![b'E'];
    reply.extend(length.to_be_bytes());
    reply.extend(fields);
    let _ = client.write_all(&reply);
}
