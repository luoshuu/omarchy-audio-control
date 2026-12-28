use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener as StdListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout};

use crate::files::{self, io_fail};
use crate::protocol::{
    self, Failure, MAX_FRAME_BYTES, MAX_SNAPSHOT_BYTES, Request, Response, SNAPSHOT_CHUNK_BYTES,
};
use crate::service::Service;
use std::io::ErrorKind;

pub const MAX_CLIENTS: usize = 16;
const MAX_CLIENT_OPERATIONS: usize = 8;
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
const SNAPSHOT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_CLIENT_TIMEOUT: Duration = Duration::from_secs(60);

static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(0);

pub struct BoundSocket {
    listener: Option<StdListener>,
    path: PathBuf,
    identity: (u64, u64),
    _lock: fs::File,
}
impl BoundSocket {
    pub fn take_listener(&mut self) -> StdListener {
        self.listener
            .take()
            .expect("listener ownership transfers once")
    }
}
impl Drop for BoundSocket {
    fn drop(&mut self) {
        if let Ok(m) = fs::symlink_metadata(&self.path) {
            if m.file_type().is_socket() && (m.dev(), m.ino()) == self.identity {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

fn probe_socket_in_use(path: &Path) -> io::Result<bool> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: sockaddr_un is a plain C struct; zero-initialization is valid.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() {
        return io_fail(
            ErrorKind::InvalidInput,
            "Socket path exceeds Unix address limit",
        );
    }
    for (dst, &src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = src as libc::c_char;
    }
    // SAFETY: creates a fresh non-blocking AF_UNIX socket owned by OwnedFd.
    let fd = unsafe {
        let raw = libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        );
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(raw)
    };
    let len =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    // SAFETY: fd is valid and addr is initialized up to len bytes.
    let rc = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&addr as *const libc::sockaddr_un).cast(),
            len,
        )
    };
    Ok(rc == 0
        || !matches!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECONNREFUSED | libc::ENOENT)
        ))
}

pub fn bind_socket(path: &Path) -> io::Result<BoundSocket> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("Socket path requires a private parent directory"))?;
    if !parent.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let uid = files::euid();
    if !files::private_directory(parent, 0o077)? {
        return io_fail(
            ErrorKind::PermissionDenied,
            "Socket parent must be private and owned by this user",
        );
    }
    let lock = files::open_private_file(&files::suffixed(path, ".lock"))?;
    let lock_meta = lock.metadata()?;
    if !lock_meta.is_file() || lock_meta.uid() != uid || lock_meta.nlink() != 1 {
        return io_fail(ErrorKind::PermissionDenied, "Unsafe socket lock");
    }
    lock.set_permissions(fs::Permissions::from_mode(0o600))?;
    // SAFETY: descriptor is owned by lock for the duration of the call.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return io_fail(
            ErrorKind::AddrInUse,
            "Another audio service owns the socket",
        );
    }
    if let Ok(m) = fs::symlink_metadata(path) {
        if !m.file_type().is_socket() || m.uid() != uid {
            return io_fail(
                ErrorKind::AlreadyExists,
                "Refusing to replace a non-owned socket",
            );
        }
        if probe_socket_in_use(path)? {
            return io_fail(ErrorKind::AddrInUse, "Socket is already in use");
        }
        fs::remove_file(path)?;
    }
    let listener = StdListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    let m = fs::symlink_metadata(path)?;
    Ok(BoundSocket {
        listener: Some(listener),
        path: path.into(),
        identity: (m.dev(), m.ino()),
        _lock: lock,
    })
}

/// Validate systemd's activation contract before taking ownership of FD 3.
pub fn systemd_listener() -> io::Result<Option<StdListener>> {
    static ADOPTED: AtomicBool = AtomicBool::new(false);
    if std::env::var("LISTEN_PID")
        .ok()
        .and_then(|p| p.parse::<u32>().ok())
        != Some(std::process::id())
    {
        return Ok(None);
    }
    match std::env::var("LISTEN_FDS").ok().as_deref() {
        Some("0") => return Ok(None),
        Some("1") => (),
        _ => return Err(io::Error::other("Expected exactly one systemd listener")),
    }
    if ADOPTED.swap(true, Ordering::AcqRel) {
        return Ok(None);
    }
    // SAFETY: fcntl/getsockopt validate FD 3 before one-time adoption with FD_CLOEXEC.
    unsafe {
        let flags = libc::fcntl(3, libc::F_GETFD);
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        for (opt, expected) in [
            (libc::SO_TYPE, libc::SOCK_STREAM),
            (libc::SO_ACCEPTCONN, 1),
            (libc::SO_DOMAIN, libc::AF_UNIX),
        ] {
            let mut val: libc::c_int = 0;
            let mut len = std::mem::size_of_val(&val) as libc::socklen_t;
            if libc::getsockopt(
                3,
                libc::SOL_SOCKET,
                opt,
                (&mut val as *mut libc::c_int).cast(),
                &mut len,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            if val != expected {
                return Err(io::Error::other(
                    "Inherited descriptor is not a listening Unix stream socket",
                ));
            }
        }
        if libc::fcntl(3, libc::F_SETFD, flags | libc::FD_CLOEXEC) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(StdListener::from_raw_fd(3)))
    }
}

/// Healthy idle subscribers have no read deadline. Once a frame starts, its deadline is fixed.
pub async fn read_frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    // The first byte starts a single deadline for the entire bounded read.
    if reader.fill_buf().await?.is_empty() {
        return Ok(None);
    }
    let mut frame = Vec::new();
    let mut bounded = tokio::io::AsyncReadExt::take(reader, MAX_FRAME_BYTES as u64 + 1);
    timeout(FRAME_TIMEOUT, bounded.read_until(b'\n', &mut frame))
        .await
        .map_err(|_| io::Error::new(ErrorKind::TimedOut, "Incomplete request frame"))??;
    if frame.len() > MAX_FRAME_BYTES {
        return io_fail(ErrorKind::InvalidData, "Request exceeds the frame limit");
    }
    if frame.pop() != Some(b'\n') {
        return io_fail(ErrorKind::UnexpectedEof, "Unterminated request");
    }
    if frame.last() == Some(&b'\r') {
        frame.pop();
    }
    Ok(Some(frame))
}

pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &impl Serialize,
) -> io::Result<()> {
    let mut encoded = protocol::encode(message).map_err(io::Error::other)?;
    if encoded.len() + 1 > MAX_FRAME_BYTES {
        return io_fail(ErrorKind::InvalidData, "Response exceeds the frame limit");
    }
    encoded.push('\n');
    timeout(WRITE_TIMEOUT, async {
        writer.write_all(encoded.as_bytes()).await?;
        writer.flush().await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Client is not reading responses"))?
}

async fn write_snapshot<W: AsyncWrite + Unpin>(
    writer: &mut W,
    snapshot: &Value,
    shutdown: &mut watch::Receiver<bool>,
) -> io::Result<()> {
    let encoded = protocol::encode(snapshot).map_err(io::Error::other)?;
    if encoded.len() > MAX_SNAPSHOT_BYTES {
        return Err(io::Error::other("Snapshot exceeds the state limit"));
    }
    let parts = encoded.len().div_ceil(SNAPSHOT_CHUNK_BYTES);
    let send = async {
        write_frame(
            writer,
            &protocol::event(
                "snapshot.begin",
                json!({"bytes": encoded.len(), "parts": parts}),
            ),
        )
        .await?;
        for (index, chunk) in encoded.as_bytes().chunks(SNAPSHOT_CHUNK_BYTES).enumerate() {
            let text = std::str::from_utf8(chunk).expect("ASCII snapshot");
            write_frame(
                writer,
                &protocol::event("snapshot.part", json!({"index": index, "text": text})),
            )
            .await?;
        }
        write_frame(writer, &protocol::event("snapshot.end", json!({}))).await
    };
    tokio::select! {
        _ = shutdown.changed() => Ok(()),
        r = timeout(SNAPSHOT_WRITE_TIMEOUT, send) => {
            r.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Client snapshot write timed out"))?
        }
    }
}

async fn write_latest_snapshot<W: AsyncWrite + Unpin>(
    writer: &mut W,
    state: &mut watch::Receiver<Arc<Value>>,
    last_revision: &mut Option<String>,
    shutdown: &mut watch::Receiver<bool>,
) -> io::Result<()> {
    let snapshot = {
        let cur = state.borrow_and_update();
        if cur["revision"].as_str() == last_revision.as_deref() {
            return Ok(());
        }
        cur.clone()
    };
    write_snapshot(writer, &snapshot, shutdown).await?;
    if !*shutdown.borrow() {
        *last_revision = snapshot["revision"].as_str().map(str::to_owned);
    }
    Ok(())
}

struct ConnectionCleanup(Option<(Arc<Service>, u64)>);
impl Drop for ConnectionCleanup {
    fn drop(&mut self) {
        if let Some((service, id)) = self.0.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move { service.connection_closed(id).await });
            }
        }
    }
}

async fn send_reply<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: Option<&str>,
    res: protocol::Result<Value>,
) -> io::Result<()> {
    write_frame(writer, &Response::new(id, res)).await
}

pub async fn serve<R, W>(
    mut reader: R,
    mut writer: W,
    service: Arc<Service>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let conn_id = NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed) + 1;
    let mut cleanup = ConnectionCleanup(Some((service.clone(), conn_id)));
    let mut state = service.subscribe();
    let (mut negotiated, mut subscribed, mut input_closed) = (false, false, false);
    let (mut last_revision, mut lease) = (None, None);
    let mut operations = JoinSet::<(String, protocol::Result<Value>)>::new();
    let handshake_deadline = Instant::now() + FRAME_TIMEOUT;
    let mut idle_deadline = Instant::now() + IDLE_CLIENT_TIMEOUT;
    let outcome: io::Result<()> = async {
        loop {
            if *shutdown.borrow() || (input_closed && operations.is_empty()) {
                return Ok(());
            }
            let incoming = {
                let read = read_frame(&mut reader);
                tokio::pin!(read);
                loop {
                    tokio::select! {
                        _ = shutdown.changed() => return Ok(()),
                        _ = tokio::time::sleep_until(handshake_deadline), if !input_closed && !negotiated => {
                            return io_fail(ErrorKind::TimedOut, "Handshake timed out");
                        }
                        _ = tokio::time::sleep_until(idle_deadline), if !input_closed && negotiated && !subscribed && operations.is_empty() => {
                            return io_fail(ErrorKind::TimedOut, "Idle client timed out");
                        }
                        Some(done) = operations.join_next(), if !operations.is_empty() => {
                            let (id, result) = done.map_err(io::Error::other)?;
                            idle_deadline = Instant::now() + IDLE_CLIENT_TIMEOUT;
                            if subscribed {
                                write_latest_snapshot(&mut writer, &mut state, &mut last_revision, &mut shutdown).await?;
                            }
                            send_reply(&mut writer, Some(&id), result).await?;
                            if input_closed && operations.is_empty() {
                                return Ok(());
                            }
                        }
                        changed = state.changed(), if !input_closed && subscribed => {
                            if changed.is_err() { return Ok(()); }
                            write_latest_snapshot(&mut writer, &mut state, &mut last_revision, &mut shutdown).await?;
                        }
                        incoming = &mut read, if !input_closed => break incoming,
                    }
                }
            };
            idle_deadline = Instant::now() + IDLE_CLIENT_TIMEOUT;
            let frame = match incoming {
                Ok(Some(f)) => f,
                Ok(None) => {
                    input_closed = true;
                    continue;
                }
                Err(err) => {
                    let _ = send_reply(
                        &mut writer,
                        None,
                        Err(Failure::new("invalid_frame", err.to_string())),
                    )
                    .await;
                    return Err(err);
                }
            };
            let request = match Request::decode(&frame) {
                Ok(r) => r,
                Err(err) => {
                    send_reply(&mut writer, None, Err(err)).await?;
                    return Ok(());
                }
            };
            if !negotiated && request.method != "hello" {
                let err = Failure::new("not_ready", "Negotiate before issuing commands");
                send_reply(&mut writer, Some(&request.id), Err(err)).await?;
                continue;
            }
            let id = request.id.clone();
            let method = request.method.as_str();
            if !matches!(method, "hello" | "health" | "state.subscribe") {
                let dispatch = if operations.len() >= MAX_CLIENT_OPERATIONS {
                    Err(Failure::new("busy", "Connection request queue is full"))
                } else { service.clone().dispatch_for(request,Some(conn_id)) };
                match dispatch {
                    Err(err) => send_reply(&mut writer, Some(&id), Err(err)).await?,
                    Ok(op) => {
                        operations.spawn(async move {
                            let res = op.await.unwrap_or_else(|_| protocol::unknown("Audio operation stopped unexpectedly"));
                            (id,res)
                        });
                    }
                }
                continue;
            }
            let result = service.handle_for(&request, Some(conn_id)).await;
            let success = result.is_ok();
            if subscribed {
                write_latest_snapshot(&mut writer, &mut state, &mut last_revision, &mut shutdown)
                    .await?;
            }
            send_reply(&mut writer, Some(&id), result).await?;
            negotiated |= success && method == "hello";
            if success && method == "state.subscribe" {
                subscribed = true;
                lease.get_or_insert_with(|| service.lease());
                write_latest_snapshot(&mut writer, &mut state, &mut last_revision, &mut shutdown)
                    .await?;
            }
        }
    }
    .await;
    cleanup.0 = None;
    service.connection_closed(conn_id).await;
    outcome
}

pub async fn serve_listener(
    listener: StdListener,
    bound: Option<BoundSocket>,
    service: Arc<Service>,
    mut shutdown: watch::Receiver<bool>,
    idle_timeout: Option<Duration>,
) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let listener = UnixListener::from_std(listener)?;
    let permits = Arc::new(Semaphore::new(MAX_CLIENTS));
    let mut clients = JoinSet::new();
    let uid = files::euid();
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = async {
                match idle_timeout {
                    Some(d) => tokio::time::sleep(d).await,
                    None => std::future::pending().await,
                }
            }, if clients.is_empty() && idle_timeout.is_some() => break,
            Some(r) = clients.join_next(), if !clients.is_empty() => {
                if let Err(e) = r { eprintln!("client task failed: {e}"); }
            }
            accepted = listener.accept() => {
                let (stream, _) = match accepted {
                    Ok(c) => c,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        eprintln!("could not accept client: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                if !stream.peer_cred().is_ok_and(|c| c.uid() == uid) {
                    continue;
                }
                let Ok(permit) = permits.clone().try_acquire_owned() else { continue; };
                let (svc, sd) = (service.clone(), shutdown.clone());
                clients.spawn(async move {
                    let _permit = permit;
                    let (r, w) = stream.into_split();
                    if let Err(e) = serve(BufReader::new(r), w, svc, sd).await {
                        eprintln!("client disconnected: {e}");
                    }
                });
            }
        }
    }
    drop((listener, bound));
    let _ = timeout(Duration::from_secs(5), async {
        while clients.join_next().await.is_some() {}
    })
    .await;
    clients.abort_all();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn partial_frames_and_multiple_requests_are_framed_correctly() {
        let (mut tx, rx) = tokio::io::duplex(128);
        let producer = tokio::spawn(async move {
            tx.write_all(b"one\r").await.unwrap();
            tokio::task::yield_now().await;
            tx.write_all(b"\ntwo\n").await.unwrap();
        });
        let mut reader = BufReader::new(rx);
        assert_eq!(read_frame(&mut reader).await.unwrap().unwrap(), b"one");
        assert_eq!(read_frame(&mut reader).await.unwrap().unwrap(), b"two");
        assert!(read_frame(&mut reader).await.unwrap().is_none());
        producer.await.unwrap();
    }
    #[tokio::test]
    async fn rejects_unterminated_and_oversized_frames() {
        let mut truncated = BufReader::new(&b"unterminated"[..]);
        assert_eq!(
            read_frame(&mut truncated).await.unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let data = vec![b'x'; MAX_FRAME_BYTES + 1];
        let mut oversized = BufReader::new(data.as_slice());
        assert_eq!(
            read_frame(&mut oversized).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    #[tokio::test]
    async fn serves_negotiated_requests_and_bounded_snapshot_parts() {
        let input = concat!(
            "{\"version\":1,\"id\":\"1\",\"method\":\"hello\"}\n",
            "{\"version\":1,\"id\":\"2\",\"method\":\"state.subscribe\"}\n",
            "{\"version\":1,\"id\":\"3\",\"method\":\"health\"}\n",
            "{\"version\":1,\"id\":\"4\",\"method\":\"health\"}\n"
        );
        let (writer, mut output) = tokio::io::duplex(16384);
        let (shutdown_tx, shutdown) = watch::channel(false);
        let task = tokio::spawn(serve(
            BufReader::new(input.as_bytes()),
            writer,
            Service::new().unwrap(),
            shutdown,
        ));
        let mut data = String::new();
        output.read_to_string(&mut data).await.unwrap();
        task.await.unwrap().unwrap();
        drop(shutdown_tx);
        let replies: Vec<Value> = data
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            replies.len(),
            7,
            "unchanged state must not accompany health replies"
        );
        assert_eq!(replies[0]["result"]["transport"], "jsonl-ascii");
        assert_eq!(replies[2]["event"], "snapshot.begin");
        let snapshot: Value =
            serde_json::from_str(replies[3]["data"]["text"].as_str().unwrap()).unwrap();
        assert!(snapshot["epoch"].is_string());
        assert_eq!(replies[4]["event"], "snapshot.end");
        assert_eq!(replies[5]["id"], "3");
        assert_eq!(replies[6]["id"], "4");
    }

    #[tokio::test]
    async fn eof_drains_dispatched_operation_replies() {
        let input = concat!(
            "{\"version\":1,\"id\":\"1\",\"method\":\"hello\"}\n",
            "{\"version\":1,\"id\":\"2\",\"method\":\"store.read\",\"params\":{\"store\":\"settings\"}}\n"
        );
        let (writer, mut output) = tokio::io::duplex(16384);
        let (shutdown_tx, shutdown) = watch::channel(false);
        let task = tokio::spawn(serve(
            BufReader::new(input.as_bytes()),
            writer,
            Service::new().unwrap(),
            shutdown,
        ));
        let mut data = String::new();
        output.read_to_string(&mut data).await.unwrap();
        task.await.unwrap().unwrap();
        drop(shutdown_tx);
        let replies: Vec<Value> = data
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["id"], "1");
        assert_eq!(replies[1]["id"], "2");
    }
}
