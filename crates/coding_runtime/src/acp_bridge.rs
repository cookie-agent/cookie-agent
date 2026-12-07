//! The local sockets an ACP agent's MCP client reaches cookie's tools
//! through (`docs/site/specs/acp-agents.md` section 9).
//!
//! A runtime opens one [`BridgeListener`] per ACP session: a Unix socket in
//! a directory only the runtime's user may enter, or a named pipe on
//! Windows that refuses remote clients. The agent runs
//! `cookie runtime mcp-bridge --socket <path>` as a stdio MCP server, and
//! [`run_bridge`] copies its standard input to the socket and the socket to
//! its standard output, one MCP message per line. The listener is removed
//! when it drops; a directory left behind by a runtime that ended without
//! dropping it (killed, or exiting at once) is removed by the next runtime
//! that opens a bridge.

use std::{io, path::Path};

use tokio::io::{AsyncRead, AsyncWrite};

/// How a bridge directory's name starts; the runtime's process ID and a
/// random part follow, `cookie-acp-<pid>-<random>`.
#[cfg(unix)]
const DIRECTORY_PREFIX: &str = "cookie-acp-";

/// One connection to a bridge socket.
pub trait BridgeStream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> BridgeStream for T {}

/// A bridge socket the runtime listens on.
pub struct BridgeListener {
    path: String,
    #[cfg(unix)]
    listener: tokio::net::UnixListener,
    /// The private directory the socket lives in, removed on drop.
    #[cfg(unix)]
    directory: std::path::PathBuf,
    /// The pipe instance the next client connects to.
    #[cfg(windows)]
    next: tokio::sync::Mutex<tokio::net::windows::named_pipe::NamedPipeServer>,
}

impl BridgeListener {
    /// Creates a socket with an unguessable name, reachable only by this
    /// user.
    pub fn bind() -> io::Result<Self> {
        let mut bytes = [0_u8; 16];
        getrandom::getrandom(&mut bytes).map_err(io::Error::other)?;
        let name = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            static SWEEP: std::sync::Once = std::sync::Once::new();
            let temp = std::env::temp_dir();
            SWEEP.call_once(|| sweep_stale(&temp));
            let directory = temp.join(format!(
                "{DIRECTORY_PREFIX}{}-{}",
                std::process::id(),
                &name[..16]
            ));
            std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
            let socket = directory.join("mcp.sock");
            let listener = match tokio::net::UnixListener::bind(&socket) {
                Ok(listener) => listener,
                Err(error) => {
                    let _ = std::fs::remove_dir_all(&directory);
                    return Err(error);
                }
            };
            Ok(Self {
                path: socket.to_string_lossy().into_owned(),
                listener,
                directory,
            })
        }
        #[cfg(windows)]
        {
            let path = format!(r"\\.\pipe\cookie-acp-{name}");
            let first = tokio::net::windows::named_pipe::ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(&path)?;
            Ok(Self {
                path,
                next: tokio::sync::Mutex::new(first),
            })
        }
    }

    /// The path [`connect`] takes.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The next client that connects.
    pub async fn accept(&self) -> io::Result<Box<dyn BridgeStream>> {
        #[cfg(unix)]
        {
            let (stream, _) = self.listener.accept().await?;
            Ok(Box::new(stream))
        }
        #[cfg(windows)]
        {
            let mut next = self.next.lock().await;
            next.connect().await?;
            let following = tokio::net::windows::named_pipe::ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.path)?;
            let connected = std::mem::replace(&mut *next, following);
            Ok(Box::new(connected))
        }
    }
}

impl Drop for BridgeListener {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
}

/// Removes the bridge directories in `temp` of this user's runtimes that
/// are gone. One whose process still runs, or that names no process (made
/// before directories named theirs), stays.
#[cfg(unix)]
fn sweep_stale(temp: &Path) {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(entries) = std::fs::read_dir(temp) else {
        return;
    };
    let own = std::process::id();
    let user = rustix::process::getuid().as_raw();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|name| name.strip_prefix(DIRECTORY_PREFIX))
            .and_then(|rest| rest.split_once('-'))
            .and_then(|(pid, _)| pid.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own || process_alive(pid) {
            continue;
        }
        let path = entry.path();
        if path
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir() && metadata.uid() == user)
        {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// Whether process `pid` may still run: only a process known to be gone
/// is not.
#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return true;
    };
    if pid <= 0 {
        return true;
    }
    // SAFETY: signal 0 sends nothing; it only checks that `pid` exists.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Connects to the bridge socket at `path`.
pub async fn connect(path: &Path) -> io::Result<Box<dyn BridgeStream>> {
    #[cfg(unix)]
    {
        Ok(Box::new(tokio::net::UnixStream::connect(path).await?))
    }
    #[cfg(windows)]
    {
        Ok(Box::new(
            tokio::net::windows::named_pipe::ClientOptions::new().open(path)?,
        ))
    }
}

/// `cookie runtime mcp-bridge --socket <path>`: copies standard input to
/// the bridge socket and the socket to standard output until either ends.
pub async fn run_bridge(path: &Path) -> io::Result<()> {
    let stream = connect(path).await?;
    let (mut socket_read, mut socket_write) = tokio::io::split(stream);
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let upstream = async {
        tokio::io::copy(&mut stdin, &mut socket_write).await?;
        tokio::io::AsyncWriteExt::shutdown(&mut socket_write).await
    };
    let downstream = async {
        tokio::io::copy(&mut socket_read, &mut stdout).await?;
        tokio::io::AsyncWriteExt::flush(&mut stdout).await
    };
    tokio::select! {
        result = upstream => result,
        result = downstream => result,
    }
}
