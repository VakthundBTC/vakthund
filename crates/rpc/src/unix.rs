//! The RPC server on the local Unix domain socket.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::{fs, io};

use axum::Router;
use axum::serve::Listener;
use jsonrpsee::server::Methods;
use tokio::net::unix::SocketAddr;
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

use crate::config::RpcConfig;
use crate::error::Error;
use crate::server::{router, serve};

/// The socket's path in a network's directory: `<datadir>/<network>/vakthund.sock`.
pub fn socket_path(dir: &Path) -> PathBuf {
    dir.join("vakthund.sock")
}

pub struct UnixRpcServer {
    socket: UnixSocket,
    router: Router,
}

impl UnixRpcServer {
    /// Opens the socket at `path`. Fails if another program is listening on it.
    pub async fn bind(path: PathBuf, config: &RpcConfig, methods: Methods) -> Result<Self, Error> {
        Ok(Self {
            socket: UnixSocket::bind(path).await?,
            router: router(config, methods),
        })
    }

    /// Runs until `shutdown` is cancelled or the server fails.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), Error> {
        serve(self.socket, self.router, shutdown).await
    }
}

/// A listening socket that only the user running the node can open. Dropping it removes its file.
struct UnixSocket {
    listener: UnixListener,
    path: PathBuf,
}

impl UnixSocket {
    async fn bind(path: PathBuf) -> Result<Self, Error> {
        let failed = |source| Error::BindUnix {
            path: path.clone(),
            source,
        };

        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(failed)?;
        }

        match UnixStream::connect(&path).await {
            Ok(_) => return Err(Error::SocketInUse(path)),
            Err(error) => match error.kind() {
                io::ErrorKind::NotFound => {}
                // Left behind by a crash.
                io::ErrorKind::ConnectionRefused => fs::remove_file(&path).map_err(failed)?,
                _ => return Err(failed(error)),
            },
        }

        let listener = UnixListener::bind(&path).map_err(failed)?;
        let socket = Self {
            listener,
            path: path.clone(),
        };

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(failed)?;
        Ok(socket)
    }
}

impl Drop for UnixSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Listener for UnixSocket {
    type Io = UnixStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        Listener::accept(&mut self.listener).await
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}
