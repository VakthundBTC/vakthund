//! The RPC server on the local Unix domain socket.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use axum::Router;
use jsonrpsee::server::Methods;
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

use crate::config::RpcConfig;
use crate::error::Error;
use crate::server::{router, serve};

/// Socket filename created under `<datadir>/<network>/`.
pub const SOCKET_NAME: &str = "vakthund.sock";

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

pub struct UnixRpcServer {
    listener: UnixListener,
    router: Router,
    _guard: SocketGuard,
}

impl UnixRpcServer {
    /// Binds a Unix socket at `path`. Fails if another instance is already listening; replaces a
    /// stale socket left behind after a crash.
    pub async fn bind(path: PathBuf, config: &RpcConfig, methods: Methods) -> Result<Self, Error> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| Error::BindUnix {
                path: path.clone(),
                source,
            })?;
        }

        if path.exists() {
            match UnixStream::connect(&path).await {
                Ok(_) => return Err(Error::SocketInUse(path)),
                Err(source) => match source.kind() {
                    ErrorKind::ConnectionRefused => {
                        fs::remove_file(&path).map_err(|source| Error::BindUnix {
                            path: path.clone(),
                            source,
                        })?;
                    }
                    ErrorKind::NotFound => {}
                    _ => {
                        return Err(Error::BindUnix { path, source });
                    }
                },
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
            router: router(config, methods),
            _guard: guard,
        })
    }

    /// Runs until `shutdown` is cancelled or the server fails.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), Error> {
        serve(self.listener, self.router, shutdown).await
    }
}
