//! The shell owns a small stdio relay. The daemon outlives a UI reload long
//! enough to verify admitted commands, then exits when its clients disappear.
use crate::files::{self, io_fail};
use serde_json::json;
use std::io::ErrorKind;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};

pub const BUILD_ID: &str = env!("AUDIO_BUILD_ID");
pub const BUILD_TARGET: &str = env!("AUDIO_BUILD_TARGET");

// Tokio's standard stdin uses an uncancellable blocking read; use AsyncFd so
// a daemon exit closes the relay immediately even while stdin remains open.
struct Pipe(tokio::io::unix::AsyncFd<std::fs::File>);
impl Pipe {
    fn new(fd: i32) -> io::Result<Self> {
        // SAFETY: duplicates standard fd with CLOEXEC and transfers ownership to File.
        let file = unsafe {
            let copy = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
            if copy < 0 {
                return Err(io::Error::last_os_error());
            }
            std::fs::File::from_raw_fd(copy)
        };
        if !matches!(
            file.metadata()?.mode() & libc::S_IFMT,
            libc::S_IFIFO | libc::S_IFSOCK | libc::S_IFCHR
        ) {
            return io_fail(
                ErrorKind::InvalidInput,
                "Plugin relay requires pipe, socket, or terminal standard I/O",
            );
        }
        // SAFETY: file owns a valid descriptor for both fcntl calls.
        unsafe {
            let flags = libc::fcntl(file.as_raw_fd(), libc::F_GETFL);
            if flags < 0
                || libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self(tokio::io::unix::AsyncFd::new(file)?))
    }
    async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0
            .async_io(tokio::io::Interest::READABLE, |mut file| file.read(buf))
            .await
    }
    async fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let n = self
                .0
                .async_io(tokio::io::Interest::WRITABLE, |mut file| file.write(bytes))
                .await?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[n..];
        }
        Ok(())
    }
}

fn socket_directory(plugin: bool) -> io::Result<PathBuf> {
    let runtime = files::xdg_runtime()
        .filter(|p| !plugin || !p.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    if !runtime.is_absolute() {
        return Err(io::Error::other("XDG_RUNTIME_DIR must be absolute"));
    }
    if plugin && !files::private_directory(&runtime, 0o022)? {
        return io_fail(
            ErrorKind::PermissionDenied,
            "XDG_RUNTIME_DIR must be a private directory owned by this user",
        );
    }
    Ok(runtime.join("omarchy-audio-control"))
}

pub fn socket_path() -> io::Result<PathBuf> {
    Ok(socket_directory(true)?.join(format!("backend-{}.sock", &BUILD_ID[..24])))
}

pub fn default_socket_path() -> io::Result<PathBuf> {
    Ok(socket_directory(false)?.join("backend.sock"))
}

pub async fn connect_verified(path: &Path) -> io::Result<UnixStream> {
    let socket = UnixStream::connect(path).await?;
    if socket.peer_cred()?.uid() != files::euid() {
        return io_fail(
            ErrorKind::PermissionDenied,
            "Refusing to connect to an audio service owned by another user",
        );
    }
    Ok(socket)
}

async fn connect_ready(path: &Path) -> io::Result<UnixStream> {
    let mut socket = connect_verified(path).await?;
    timeout(Duration::from_secs(1), async {
        crate::server::write_frame(
            &mut socket,
            &json!({"version": 1, "id": "relay-startup", "method": "hello", "params": {}}),
        )
        .await?;
        let frame = crate::server::read_frame(&mut BufReader::new(&mut socket))
            .await?
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        let reply: serde_json::Value = serde_json::from_slice(&frame)?;
        if reply["version"] != 1
            || reply["id"] != "relay-startup"
            || reply["result"]["buildId"] != BUILD_ID
        {
            return io_fail(
                ErrorKind::InvalidData,
                "Audio backend startup identity mismatch",
            );
        }
        Ok(())
    })
    .await
    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    Ok(socket)
}

fn spawn_plugin_daemon() -> io::Result<tokio::process::Child> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("--plugin-daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe; detaches daemon from relay's process group.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    cmd.spawn()
}

pub async fn relay() -> io::Result<()> {
    let (stdin, stdout, path) = (Pipe::new(0)?, Pipe::new(1)?, socket_path()?);
    let socket = match connect_ready(&path).await {
        Ok(s) => s,
        Err(_) => {
            let (mut child, mut spawns) = (Some(spawn_plugin_daemon()?), 1u8);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(s) = connect_ready(&path).await {
                    break s;
                }
                if child
                    .as_mut()
                    .is_some_and(|c| c.try_wait().ok().flatten().is_some())
                {
                    child = None;
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::other(
                        "Audio backend could not start; check runtime permissions and PipeWire dependencies",
                    ));
                }
                sleep(Duration::from_millis(25)).await;
                if child.is_none() && spawns < 8 {
                    if let Ok(s) = connect_ready(&path).await {
                        break s;
                    }
                    child = Some(spawn_plugin_daemon()?);
                    spawns += 1;
                }
            }
        }
    };
    let (mut reader, mut writer) = socket.into_split();
    let up = async {
        let mut buf = [0; 8192];
        loop {
            let n = stdin.read(&mut buf).await?;
            if n == 0 {
                return Ok::<_, io::Error>(());
            }
            writer.write_all(&buf[..n]).await?;
        }
    };
    let down = async {
        let mut buf = [0; 8192];
        loop {
            let n = reader.read(&mut buf).await?;
            if n == 0 {
                return Ok::<_, io::Error>(());
            }
            stdout.write_all(&buf[..n]).await?;
        }
    };
    tokio::select! { r = up => r, r = down => r }
}
