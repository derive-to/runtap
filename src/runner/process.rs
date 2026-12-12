use super::{Result, RunnerError};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::{
    fs::{self, DirBuilder},
    io,
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            fs::DirBuilderExt,
            net::UnixListener,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::{
    fs::{File, OpenOptions},
    os::unix::fs::OpenOptionsExt,
};

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
))]
#[path = "assets.rs"]
mod assets;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const ESBUILD_SHA: &str = "10b6243df618d374bb2d5c9cfbe7052e1405f6aa4e53a6164f11a91b9f2e1384";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const WORKERD_SHA: &str = "16b474b900aed8c5ee321c12e3a591e36879fce446cf3bf614dcfe3ff6c158b2";

#[cfg(all(
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
#[path = "linux.rs"]
mod linux;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "darwin_permissions.rs"]
mod permissions;

pub(super) struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> Result<Self> {
        Self::in_directory(&Path::new("/tmp").canonicalize()?)
    }

    fn in_directory(parent: &Path) -> Result<Self> {
        let path = parent.join(format!("rt-{}", random_id()?));
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn dir(&self, name: &str) -> Result<PathBuf> {
        let path = self.path().join(name);
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn random_id() -> Result<String> {
    let mut bytes = [0; 20];
    getrandom::fill(&mut bytes).map_err(|_| RunnerError::Entropy)?;
    Ok(hex::encode(bytes))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const ESBUILD_LIMIT: u64 = 16 * 1024 * 1024;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const WORKERD_LIMIT: u64 = 192 * 1024 * 1024;

pub(super) struct Programs {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    _temporary: Option<Scratch>,
    pub esbuild: PathBuf,
    pub workerd: PathBuf,
}

impl Programs {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn open(path: &Path, profile: &Path) -> Result<Self> {
        if !Path::new("/usr/bin/sandbox-exec").is_file() {
            return Err(RunnerError::UnsupportedPlatform);
        }
        let (cache, temporary) = if let Some(cache) = private_cache(profile)? {
            (cache, None)
        } else {
            let scratch = Scratch::new()?;
            (scratch.path().to_owned(), Some(scratch))
        };
        let esbuild = cached_program(path, &cache, "esbuild", ESBUILD_LIMIT, ESBUILD_SHA)?;
        let workerd = cached_program(path, &cache, "workerd", WORKERD_LIMIT, WORKERD_SHA)?;
        Ok(Self {
            _temporary: temporary,
            esbuild,
            workerd,
        })
    }

    #[cfg(all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ))]
    pub fn open(path: &Path, _: &Path) -> Result<Self> {
        linux::programs(path)
    }

    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )))]
    pub fn open(_: &Path, _: &Path) -> Result<Self> {
        Err(RunnerError::UnsupportedPlatform)
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn private_cache(profile: &Path) -> Result<Option<PathBuf>> {
    if !permissions::trusted_profile(profile)? {
        return Ok(None);
    }
    let uid = unsafe { libc::geteuid() };
    let cache = profile.join("runner");
    match DirBuilder::new().mode(0o700).create(&cache) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = fs::symlink_metadata(&cache)?;
    if !metadata.is_dir() {
        return Err(RunnerError::Invalid("runner cache directory"));
    }
    if !permissions::executable_local_volume(&cache)? {
        return Ok(None);
    }
    if metadata.uid() != uid
        || metadata.mode() & 0o7777 != 0o700
        || !permissions::no_acl_grants(&cache)?
    {
        return Err(RunnerError::Invalid("runner cache directory"));
    }
    Ok(Some(cache))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn cached_program(
    source: &Path,
    cache: &Path,
    name: &'static str,
    max_bytes: u64,
    hash: &str,
) -> Result<PathBuf> {
    let source = source.join(name);
    let target = cache.join(format!("{name}-{hash}"));
    match fs::symlink_metadata(&target) {
        Ok(_) => {
            let cached = assets::open_asset(&target, name, max_bytes)
                .map_err(|_| RunnerError::UnapprovedCache(name))?;
            let metadata = cached.metadata()?;
            if metadata.uid() != unsafe { libc::geteuid() }
                || metadata.mode() & 0o7777 != 0o500
                || metadata.nlink() != 1
                || !permissions::no_acl_grants(&target)?
            {
                return Err(RunnerError::UnapprovedCache(name));
            }
            assets::pin(&source, name, max_bytes, hash, io::sink())?;
            assets::verify_copy(cached, name, max_bytes, hash, io::sink())
                .map_err(|_| RunnerError::UnapprovedCache(name))?;
            return Ok(target);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let staging = Scratch::in_directory(cache)?;
    let temporary = staging.path().join(name);
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o500)
        .open(&temporary)?;
    output.set_permissions(fs::Permissions::from_mode(0o500))?;
    if !permissions::no_acl_grants(&temporary)? {
        return Err(RunnerError::UnapprovedAsset(name));
    }
    assets::pin(&source, name, max_bytes, hash, &output)?;
    output.sync_all()?;
    fs::rename(temporary, &target)?;
    File::open(cache)?.sync_all()?;
    Ok(target)
}

pub(super) fn command(program: &Path, source: &Path, ipc: Option<&Path>) -> Result<Command> {
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ))]
    return linux::command(program, source, ipc);

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return Ok(darwin_command(program, source, ipc));

    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )))]
    {
        let _ = (program, source, ipc);
        Err(RunnerError::UnsupportedPlatform)
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn darwin_command(program: &Path, source: &Path, ipc: Option<&Path>) -> Command {
    use std::process::Stdio;
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.arg("-p").arg(include_str!("darwin.sb"));
    let disabled_ipc = source.with_file_name("no-ipc");
    for (name, value) in [
        ("PROGRAM", program),
        ("SOURCE", source),
        ("IPC", ipc.unwrap_or(&disabled_ipc)),
    ] {
        let mut argument = std::ffi::OsString::from(format!("{name}="));
        argument.push(value);
        command.arg("-D").arg(argument);
    }
    command
        .arg(program)
        .env_clear()
        .env("PWD", source)
        .current_dir(source)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let fd_limit = unsafe { libc::getdtablesize() };
    unsafe {
        command.pre_exec(move || {
            for fd in 3..fd_limit {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags >= 0
                    && flags & libc::FD_CLOEXEC == 0
                    && libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            limit_resources()
        });
    }
    command
}

fn limit_resources() -> io::Result<()> {
    for (resource, maximum) in [
        (libc::RLIMIT_CORE, 0),
        (libc::RLIMIT_CPU, 30),
        (libc::RLIMIT_FSIZE, 16 * 1024 * 1024),
        (libc::RLIMIT_NOFILE, 128),
    ] {
        let limit = libc::rlimit {
            rlim_cur: maximum,
            rlim_max: maximum,
        };
        if unsafe { libc::setrlimit(resource, &limit) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(super) fn pass_listener(command: &mut Command, listener: UnixListener) -> RawFd {
    let fd = listener.as_raw_fd();
    unsafe {
        command.pre_exec(move || allow_inherited_fd(listener.as_raw_fd()));
    }
    fd
}

pub(super) fn allow_inherited_fd(fd: RawFd) -> io::Result<()> {
    if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn spawn(command: Command) -> io::Result<tokio::process::Child> {
    tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
}

#[cfg(target_os = "linux")]
pub(super) fn limit_program_memory(command: &mut Command) {
    let bytes = 512 * 1024 * 1024;
    unsafe {
        command.pre_exec(move || {
            let limit = libc::rlimit {
                rlim_cur: bytes,
                rlim_max: bytes,
            };
            if libc::setrlimit(libc::RLIMIT_DATA, &limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

pub(super) async fn program_memory_budget(pid: Option<u32>) {
    #[cfg(target_os = "macos")]
    if let Some(pid) = pid {
        let mut sample = tokio::time::interval(std::time::Duration::from_millis(20));
        loop {
            sample.tick().await;
            let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
            let len = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
            let written = unsafe {
                libc::proc_pidinfo(
                    pid as libc::c_int,
                    libc::PROC_PIDTASKINFO,
                    0,
                    info.as_mut_ptr().cast(),
                    len,
                )
            };
            if written == len && unsafe { info.assume_init() }.pti_resident_size > 512 * 1024 * 1024
            {
                return;
            }
        }
    }
    let _ = pid;
    std::future::pending::<()>().await;
}

pub(super) async fn stop(child: &mut tokio::process::Child) {
    if matches!(child.try_wait(), Ok(None)) {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), child.kill()).await;
    }
}

pub(super) fn exit_detail(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exit {code}"),
        (_, Some(signal)) => format!("signal {signal}"),
        _ => "no exit code".into(),
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod macos_tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn profile() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

    #[test]
    fn authenticated_program_reuses_its_inode_and_refuses_changed_bytes() {
        let configured = tempfile::tempdir().unwrap();
        let profile = profile();
        let fixture = b"reviewed executable fixture";
        let hash = hex::encode(Sha256::digest(fixture));
        let source = configured.path().join("workerd");
        fs::write(&source, fixture).unwrap();
        let cache = private_cache(&profile.path().canonicalize().unwrap())
            .unwrap()
            .unwrap();

        let initial = cached_program(configured.path(), &cache, "workerd", 1024, &hash).unwrap();
        let metadata = fs::metadata(&initial).unwrap();
        let reopened = cached_program(configured.path(), &cache, "workerd", 1024, &hash).unwrap();
        assert_eq!(reopened, initial);
        assert_eq!(fs::metadata(&reopened).unwrap().ino(), metadata.ino());
        assert_eq!(metadata.mode() & 0o7777, 0o500);

        fs::write(&source, b"wrong configured bytes").unwrap();
        assert!(matches!(
            cached_program(configured.path(), &cache, "workerd", 1024, &hash),
            Err(RunnerError::UnapprovedAsset("workerd"))
        ));
        fs::write(&source, fixture).unwrap();
        fs::set_permissions(&reopened, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&reopened, b"wrong cached bytes").unwrap();
        fs::set_permissions(&reopened, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(matches!(
            cached_program(configured.path(), &cache, "workerd", 1024, &hash),
            Err(RunnerError::UnapprovedCache("workerd"))
        ));
    }

    #[test]
    fn cached_approved_bytes_cannot_be_substituted_by_a_link() {
        let configured = tempfile::tempdir().unwrap();
        let profile = profile();
        let fixture = b"reviewed executable fixture";
        let hash = hex::encode(Sha256::digest(fixture));
        let source = configured.path().join("workerd");
        fs::write(&source, fixture).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o500)).unwrap();
        let cache = private_cache(&profile.path().canonicalize().unwrap())
            .unwrap()
            .unwrap();
        let target = cache.join(format!("workerd-{hash}"));
        std::os::unix::fs::symlink(&source, &target).unwrap();
        assert!(matches!(
            cached_program(configured.path(), &cache, "workerd", 1024, &hash),
            Err(RunnerError::UnapprovedCache("workerd"))
        ));
        fs::remove_file(&target).unwrap();
        fs::hard_link(&source, &target).unwrap();
        assert!(matches!(
            cached_program(configured.path(), &cache, "workerd", 1024, &hash),
            Err(RunnerError::UnapprovedCache("workerd"))
        ));
    }
}
