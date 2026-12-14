use std::{
    env, fs, io,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use rmcp::{
    RoleServer, ServiceExt,
    transport::{async_rw::AsyncRwTransport, stdio_pipes},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy},
    net::{UnixListener, UnixStream},
    sync::Notify,
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use zeroize::Zeroizing;

use crate::{
    access::{Accounts, Transport, VaultKey, digest, secret_syntax},
    service::{Profile, Result},
};

use super::{Mcp, PublishedTools};

pub const STDIO_AUDIENCE: &str = "runtap:stdio:local";
pub const STDIO_TOKEN_ENV: &str = "RUNTAP_MCP_STDIO_TOKEN";

pub(super) fn client_launch(profile: &Path) -> Option<Value> {
    let exe = env::current_exe().ok()?;
    let home = env::var_os("HOME").map(PathBuf::from);
    let command = client_command(exe, home.as_deref());
    Some(json!({
        "command": command.to_str()?,
        "args": ["--profile", profile.to_str()?, "stdio"],
        "token_env": STDIO_TOKEN_ENV,
    }))
}

fn client_command(exe: PathBuf, home: Option<&Path>) -> PathBuf {
    let command = exe
        .parent()
        .filter(|directory| directory.ends_with("libexec"))
        .and_then(Path::parent)
        .filter(|directory| directory.join("release.json").is_file())
        .map(|directory| directory.join("runtap"))
        .filter(|launcher| launcher.is_file())
        .unwrap_or(exe);
    let target = command.canonicalize();
    home.map(|home| home.join(".local/bin/runtap"))
        .filter(|shim| {
            target
                .as_ref()
                .is_ok_and(|target| shim.canonicalize().is_ok_and(|path| path == *target))
        })
        .unwrap_or(command)
}

const SOCKET_FILE: &str = "mcp.sock";
const MAX_CONNECTIONS: usize = 32;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPTED: u8 = 1;

pub struct StdioBridge {
    task: JoinHandle<()>,
    stop: Arc<Notify>,
    socket: PathBuf,
}

impl StdioBridge {
    /// Start while holding the profile's exclusive service lease.
    pub fn start(
        profile: &Path,
        accounts: Arc<Accounts>,
        dispatch: Arc<PublishedTools>,
        origin: Arc<str>,
    ) -> Result<Self> {
        if fs::metadata(profile)?.permissions().mode() & 0o077 != 0 {
            return Err("The stdio socket needs a private Local profile".into());
        }
        let socket = profile.join(SOCKET_FILE);
        remove_socket(&socket)?;
        let listener = UnixListener::bind(&socket).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "Cannot bind Local stdio socket at {}: {error}",
                    socket.display()
                ),
            )
        })?;
        if let Err(error) = fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)) {
            let _ = remove_socket(&socket);
            return Err(error.into());
        }
        let stop = Arc::new(Notify::new());
        let task = tokio::spawn(accept(listener, accounts, dispatch, origin, stop.clone()));
        Ok(Self { task, stop, socket })
    }

    pub(crate) async fn stop(mut self) {
        self.stop.notify_one();
        let _ = (&mut self.task).await;
    }
}

impl Drop for StdioBridge {
    fn drop(&mut self) {
        self.task.abort();
        let _ = remove_socket(&self.socket);
    }
}

fn remove_socket(socket: &Path) -> io::Result<()> {
    match fs::symlink_metadata(socket) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(socket),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Path is not a Local stdio socket",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

async fn accept(
    listener: UnixListener,
    accounts: Arc<Accounts>,
    dispatch: Arc<PublishedTools>,
    origin: Arc<str>,
    stop: Arc<Notify>,
) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stop.notified() => break,
            _ = connections.join_next(), if !connections.is_empty() => {}
            result = listener.accept() => {
                let Ok((socket, _)) = result else { break };
                if connections.len() < MAX_CONNECTIONS {
                    connections.spawn(serve(socket, accounts.clone(), dispatch.clone(), origin.clone()));
                }
            }
        }
    }
    connections.shutdown().await;
}

async fn serve(
    mut socket: UnixStream,
    accounts: Arc<Accounts>,
    dispatch: Arc<PublishedTools>,
    origin: Arc<str>,
) {
    let mut token = Zeroizing::new([0; 64]);
    if !matches!(
        timeout(HANDSHAKE_TIMEOUT, socket.read_exact(token.as_mut())).await,
        Ok(Ok(_))
    ) {
        return;
    }
    let Ok(supplied) = std::str::from_utf8(token.as_ref()) else {
        return;
    };
    let Ok(actor) = accounts.authenticate_agent(supplied, STDIO_AUDIENCE, Transport::Stdio) else {
        return;
    };
    drop(token);
    if socket.write_all(&[ACCEPTED]).await.is_err() {
        return;
    }
    let (reader, writer) = socket.into_split();
    let transport = AsyncRwTransport::<RoleServer, _, _>::new(reader, writer)
        .with_max_line_length(MAX_MESSAGE_BYTES);
    let server = Mcp {
        accounts,
        dispatch,
        stdio_actor: Some(actor),
        origin,
    };
    if let Ok(service) = server.serve(transport).await {
        let _ = service.waiting().await;
    }
}

pub(super) fn seal_desktop(profile: &Profile, id: &str, secret: &str, token: &str) -> Result<()> {
    let key = VaultKey::new(Zeroizing::new(digest(secret.as_bytes())));
    let sealed = key.seal_blob(id.as_bytes(), token.as_bytes())?;
    profile.write_durable(&format!("stdio-{id}"), &sealed)?;
    Ok(())
}

fn open_desktop(profile: &Profile, id: &str, secret: &str) -> Result<Zeroizing<Vec<u8>>> {
    if !secret_syntax(id) || !secret_syntax(secret) {
        return Err("Invalid desktop connection".into());
    }
    let reconnect = "Reconnect Claude Desktop in Connections → Agents and replace its settings.";
    let key = VaultKey::new(Zeroizing::new(digest(secret.as_bytes())));
    let file = fs::read(profile.dir().join(format!("stdio-{id}"))).map_err(|_| reconnect)?;
    key.open_blob(id.as_bytes(), &file)
        .map_err(|_| reconnect.into())
}

pub async fn relay(profile: &Profile, token_env: &str) -> Result<()> {
    if profile.local_restore_hold()? {
        return Err("Agent connections are on hold during restore review.".into());
    }
    let token = Zeroizing::new(env::var(token_env).map_err(|_| {
        format!("Set {token_env} privately in your client using Connections → Agents → Advanced setup → Scoped tokens. For automatic setup, run runtap guide connect.")
    })?);
    let credential = if let Some((id, secret)) = token.split_once('.') {
        open_desktop(profile, id, secret)?
    } else if secret_syntax(&token) {
        Zeroizing::new(token.as_bytes().to_vec())
    } else {
        return Err("Invalid scoped Local stdio grant".into());
    };
    drop(token);
    let path = profile.dir().join(SOCKET_FILE);
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| format!("Cannot find Local stdio. Start the selected profile: {error}"))?;
    if !metadata.file_type().is_socket() || metadata.permissions().mode() & 0o077 != 0 {
        return Err("The selected profile has no private Local stdio socket".into());
    }
    let mut socket = UnixStream::connect(path).await.map_err(|error| {
        format!("Cannot connect to Local stdio. Start the selected profile: {error}")
    })?;
    socket.write_all(&credential).await?;
    drop(credential);
    let mut acknowledgement = [0];
    if !matches!(
        timeout(HANDSHAKE_TIMEOUT, socket.read_exact(&mut acknowledgement)).await,
        Ok(Ok(_))
    ) || acknowledgement != [ACCEPTED]
    {
        return Err("Local service rejected the scoped stdio grant".into());
    }
    let (mut stdin, mut stdout) = stdio_pipes();
    let (mut reader, mut writer) = socket.into_split();
    let upstream = async {
        copy(&mut stdin, &mut writer).await?;
        writer.shutdown().await
    };
    let downstream = async {
        copy(&mut reader, &mut stdout).await?;
        stdout.flush().await
    };
    tokio::pin!(upstream, downstream);
    tokio::select! {
        result = &mut upstream => {
            result?;
            downstream.await?;
        }
        result = &mut downstream => result?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn detected_launcher_prefers_only_its_matching_installed_shim() {
        let directory = tempfile::tempdir().unwrap();
        let install = directory.path().join("archive");
        let bin = directory.path().join(".local/bin");
        fs::create_dir_all(install.join("libexec")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let launcher = install.join("runtap");
        let exe = install.join("libexec/runtap");
        for path in [&launcher, &exe, &install.join("release.json")] {
            fs::write(path, []).unwrap();
        }
        let shim = bin.join("runtap");
        symlink(&exe, &shim).unwrap();
        assert_eq!(
            client_command(exe.clone(), Some(directory.path())),
            launcher
        );
        fs::remove_file(&shim).unwrap();
        symlink(&launcher, &shim).unwrap();
        assert_eq!(client_command(exe, Some(directory.path())), shim);
    }
}
