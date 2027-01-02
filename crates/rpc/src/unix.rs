//! Local Unix domain socket server serving newline-delimited JSON-RPC 2.0.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use interfaces::block_sync::BlockSync;
use interfaces::chain::Chain;
use interfaces::net::Net;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::api::RpcService;
use crate::error::{Error, RpcError};
use crate::types::JsonRpcResponse;

/// Socket filename created under `<datadir>/<network>/`.
pub const SOCKET_NAME: &str = "vakthund.sock";

/// Maximum size of a single newline-delimited JSON-RPC request line (2 MiB, matching HTTP).
const MAX_LINE_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum time graceful shutdown waits for in-flight Unix RPC requests to finish.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// Delay before accepting again after a failure, as `axum` does for the HTTP server.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Canonical Unix socket path for a network directory (`<datadir>/<network>/vakthund.sock`).
pub fn socket_path(dir: &Path) -> PathBuf {
    dir.join(SOCKET_NAME)
}

/// Removes the socket file when the server exits or is dropped.
struct SocketGuard(PathBuf);

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub struct UnixRpcServer<N, C, B> {
    listener: UnixListener,
    service: Arc<RpcService<N, C, B>>,
    _guard: SocketGuard,
}

impl<N: Net + 'static, C: Chain + 'static, B: BlockSync + 'static> UnixRpcServer<N, C, B> {
    /// Binds a Unix socket at `path`. Fails if another instance is already listening; replaces a
    /// stale socket left behind after a crash.
    pub async fn bind(path: PathBuf, service: Arc<RpcService<N, C, B>>) -> Result<Self, Error> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| Error::BindUnix {
                path: path.clone(),
                source,
            })?;
        }
        if path.exists() {
            match UnixStream::connect(&path).await {
                Ok(_) => return Err(Error::SocketInUse(path)),
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::ConnectionRefused | ErrorKind::NotFound
                    ) =>
                {
                    fs::remove_file(&path).map_err(|source| Error::BindUnix {
                        path: path.clone(),
                        source,
                    })?;
                }
                Err(source) => return Err(Error::BindUnix { path, source }),
            }
        }
        let listener = UnixListener::bind(&path).map_err(|source| Error::BindUnix {
            path: path.clone(),
            source,
        })?;
        let guard = SocketGuard(path.clone());
        // Restrict socket access to the user running the node.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(|source| {
            Error::BindUnix {
                path: path.clone(),
                source,
            }
        })?;
        Ok(Self {
            listener,
            service,
            _guard: guard,
        })
    }

    /// Accepts Unix socket clients until `shutdown` is cancelled, then waits briefly for in-flight
    /// requests to flush their responses.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), Error> {
        let Self {
            listener,
            service,
            _guard,
        } = self;
        let tracker = TaskTracker::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        // Not a node failure: too many open connections, for example.
                        time::sleep(ACCEPT_RETRY_DELAY).await;
                        continue;
                    };
                    let service = Arc::clone(&service);
                    let shutdown = shutdown.clone();
                    tracker.spawn(async move {
                        handle_connection(stream, service, shutdown).await;
                    });
                }
                () = shutdown.cancelled() => break,
            }
        }
        tracker.close();
        let _ = time::timeout(STOP_TIMEOUT, tracker.wait()).await;
        Ok(())
    }
}

async fn handle_connection<N: Net, C: Chain, B: BlockSync>(
    stream: UnixStream,
    service: Arc<RpcService<N, C, B>>,
    shutdown: CancellationToken,
) {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut limited = (&mut reader).take(MAX_LINE_BYTES + 1);
        let read = tokio::select! {
            result = limited.read_until(b'\n', &mut line) => result,
            () = shutdown.cancelled() => break,
        };
        let Ok(n) = read else {
            break;
        };
        if n == 0 {
            break;
        }
        let too_long = (line.len() as u64) > MAX_LINE_BYTES;
        let reply = if too_long {
            JsonRpcResponse::error(
                serde_json::Value::Null,
                RpcError::invalid_request("request line exceeds 2 MiB limit"),
            )
        } else {
            while matches!(line.last(), Some(b'\n' | b'\r')) {
                line.pop();
            }
            if line.is_empty() {
                continue;
            }
            match service.handle_command(&line).await {
                Some(reply) => reply,
                None => continue,
            }
        };
        let mut payload = serde_json::to_vec(&reply).unwrap_or_else(|_| {
            br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"serialization failed"}}"#
                .to_vec()
        });
        payload.push(b'\n');
        if writer.write_all(&payload).await.is_err() || writer.flush().await.is_err() || too_long {
            break;
        }
    }
}
