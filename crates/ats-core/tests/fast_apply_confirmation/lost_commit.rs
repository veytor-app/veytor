use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ats_core::db::DbError;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixListener, UnixStream};

use super::mail::{confirmation_mail, counting};
use super::*;

/// Relays connections on a socket in `directory` to the database. The first `COMMIT` reaches it, and its answer does not come
/// back.
fn listen(server: PgConnectOptions, directory: &Path) {
    let name = format!(".s.PGSQL.{}", server.get_port());
    let listener = UnixListener::bind(directory.join(&name)).unwrap();
    let lose = Arc::new(AtomicBool::new(true));
    tokio::spawn(async move {
        loop {
            let (client, _) = listener.accept().await.unwrap();
            let lose = lose.clone();
            // CI reaches its database over TCP, an agent's host over a socket.
            if let Some(socket) = server.get_socket() {
                let database = UnixStream::connect(socket.join(&name)).await.unwrap();
                tokio::spawn(relay(client, database, lose));
            } else {
                let address = (server.get_host(), server.get_port());
                let database = TcpStream::connect(address).await.unwrap();
                tokio::spawn(relay(client, database, lose));
            }
        }
    });
}

async fn relay(
    mut client: UnixStream,
    mut database: impl AsyncRead + AsyncWrite + Unpin,
    lose: Arc<AtomicBool>,
) {
    let mut up = [0; 8192];
    let mut down = [0; 8192];
    loop {
        tokio::select! {
            read = client.read(&mut up) => {
                let Ok(read @ 1..) = read else { return };
                let commit = up[..read].windows(7).any(|bytes| bytes == b"COMMIT\0");
                if database.write_all(&up[..read]).await.is_err() {
                    return;
                }
                if commit && lose.swap(false, Ordering::SeqCst) {
                    // Its completion shows that the commit took effect. What was left of the
                    // previous answer can still arrive before it.
                    let mut answer = Vec::new();
                    while !answer.windows(7).any(|bytes| bytes == b"COMMIT\0") {
                        let Ok(read @ 1..) = database.read(&mut down).await else {
                            return;
                        };
                        answer.extend_from_slice(&down[..read]);
                    }
                    return;
                }
            }
            read = database.read(&mut down) => {
                let Ok(read @ 1..) = read else { return };
                if client.write_all(&down[..read]).await.is_err() {
                    return;
                }
            }
        }
    }
}

#[tokio::test]
async fn an_email_whose_claim_commit_lost_its_answer_is_sent_once_by_a_later_drain() {
    let fixture = fixture().await;
    fixture.submit("New Person", 'a').await;
    let options = fixture.database.connect_options();
    // Under `/tmp`, because the path of a socket is limited to about a hundred bytes.
    let directory = PathBuf::from(format!("/tmp/talvoro-relay-{}", Uuid::new_v4().simple()));
    std::fs::create_dir(&directory).unwrap();
    listen(options.clone(), &directory);
    let pool = PgPool::connect_lazy_with(options.socket(&directory).ssl_mode(PgSslMode::Disable));
    let sender = counting();
    let mail = confirmation_mail(&fixture, sender.clone()).with_pool(pool);

    assert!(matches!(mail.drain().await, Err(DbError::Unavailable(_))));
    let claimed: i64 = fixture
        .scalar("SELECT count(*) FROM confirmation_email_outbox WHERE claimed_at IS NOT NULL")
        .await;
    assert_eq!(claimed, 1, "the commit took effect");

    assert_eq!(mail.drain().await.unwrap(), 1);
    assert_eq!(mail.drain().await.unwrap(), 0);

    assert_eq!(sender.sends.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(directory).unwrap();
}
