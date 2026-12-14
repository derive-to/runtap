use std::{
    fs, io,
    net::SocketAddrV4,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
    serve::Listener,
};
use serde::{Deserialize, Serialize};
use tokio::net::{UnixListener, UnixStream, unix::SocketAddr};

use super::{HostState, Profile, Result, authority};

fn socket_path(profile: &Profile) -> PathBuf {
    profile.dir().join("ctl.sock")
}

#[derive(Deserialize, Serialize)]
pub struct Connection {
    address: SocketAddrV4,
    pub pid: u32,
    #[serde(skip)]
    socket: PathBuf,
}

impl Connection {
    pub(super) fn new(address: SocketAddrV4, profile: &Profile) -> Self {
        Self {
            address,
            pid: std::process::id(),
            socket: socket_path(profile),
        }
    }

    pub(super) fn in_profile(mut self, profile: &Profile) -> Self {
        self.socket = socket_path(profile);
        self
    }

    pub fn origin(&self) -> String {
        format!("http://{}", authority(self.address))
    }

    pub fn client(&self, timeout: Duration) -> Result<reqwest::Client> {
        let metadata = fs::symlink_metadata(&self.socket)?;
        if !self.address.ip().is_loopback()
            || !metadata.file_type().is_socket()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err("Invalid Local control socket".into());
        }
        Ok(reqwest::Client::builder()
            .unix_socket(self.socket.clone())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .build()?)
    }

    pub async fn is_ready(&self) -> Result<bool> {
        let Err(error) = self
            .request(Method::GET, "status", StatusCode::NO_CONTENT)
            .await
        else {
            return Ok(true);
        };
        let mut cause: Option<&dyn std::error::Error> = Some(error.as_ref());
        while let Some(err) = cause {
            if err
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
            {
                return Err("This process cannot access the running Runtap profile. Use a scoped Runtap MCP connection or ask the user to run the command in their terminal. Restarting Runtap will not grant access.".into());
            }
            cause = err.source();
        }
        Ok(false)
    }

    pub async fn pair(&self) -> Result<String> {
        Ok(self
            .request(Method::POST, "pair", StatusCode::OK)
            .await?
            .json()
            .await?)
    }

    pub async fn stop(&self) -> Result<()> {
        self.request(Method::POST, "stop", StatusCode::NO_CONTENT)
            .await?;
        Ok(())
    }

    async fn request(
        &self,
        method: Method,
        action: &str,
        expected: StatusCode,
    ) -> Result<reqwest::Response> {
        let response = self
            .client(Duration::from_millis(300))?
            .request(method, format!("{}/_control/{action}", self.origin()))
            .send()
            .await?;
        if response.status() != expected {
            return Err("Unexpected Local service response".into());
        }
        Ok(response)
    }
}

pub(super) struct Socket {
    listener: UnixListener,
    path: PathBuf,
    uid: u32,
}

impl Socket {
    pub(super) fn bind(profile: &Profile) -> Result<Self> {
        let uid = unsafe { libc::geteuid() };
        let metadata = fs::metadata(profile.dir())?;
        if metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
            return Err(
                "Local control requires a profile owned by the daemon user with mode 0700".into(),
            );
        }
        let path = socket_path(profile);
        unlink(&path, uid)?;
        let socket = Self {
            listener: UnixListener::bind(&path)?,
            path,
            uid,
        };
        fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o600))?;
        Ok(socket)
    }
}

fn unlink(path: &Path, uid: u32) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() && metadata.uid() == uid => {
            fs::remove_file(path)
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "The Local control path is not a socket owned by the daemon user",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = unlink(&self.path, self.uid);
    }
}

impl Listener for Socket {
    type Io = UnixStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, address) = Listener::accept(&mut self.listener).await;
            if stream
                .peer_cred()
                .is_ok_and(|credentials| credentials.uid() == self.uid)
            {
                return (stream, address);
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

#[derive(Clone)]
pub(crate) struct LocalCli;

pub(super) async fn local_boundary(mut request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if !(matches!(
        path,
        "/api/apps"
            | "/api/catalog"
            | "/api/catalog/install"
            | "/api/catalog/inspect"
            | "/api/catalog/update"
    ) || (path == "/api/instance" && request.method() == Method::GET)
        || path.starts_with("/api/apps/")
        || path.starts_with("/api/mcp/approvals/")
        || path.starts_with("/_control/"))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    request.extensions_mut().insert(LocalCli);
    next.run(request).await
}

pub(super) fn routes() -> Router<HostState> {
    Router::new()
        .route("/_control/status", get(|| async { StatusCode::NO_CONTENT }))
        .route("/_control/pair", post(control_pair))
        .route("/_control/stop", post(control_stop))
}

async fn control_pair(
    State(state): State<HostState>,
) -> std::result::Result<Json<String>, StatusCode> {
    state
        .pairing_url()
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn control_stop(State(state): State<HostState>) -> StatusCode {
    state.stop.notify_one();
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn private_socket_cleans_up_without_replacing_other_files() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::open(Some(directory.path().join("local"))).unwrap();
        let socket = Socket::bind(&profile).unwrap();
        let metadata = fs::symlink_metadata(&socket.path).unwrap();
        assert!(metadata.file_type().is_socket());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        let _client = UnixStream::connect(&socket.path).await.unwrap();
        let (peer, _) = {
            let mut socket = socket;
            socket.accept().await
        };
        assert_eq!(peer.peer_cred().unwrap().uid(), metadata.uid());
        let path = socket_path(&profile);
        assert!(!path.exists());
        fs::write(&path, "keep me").unwrap();
        assert!(Socket::bind(&profile).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "keep me");
    }
}
