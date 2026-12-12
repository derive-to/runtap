use super::{Programs, Result, RunnerError, Scratch, allow_inherited_fd, assets::pin, exit_detail};
use std::{
    ffi::CString,
    fs::File,
    io::{self, Seek, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Platform {
    esbuild: &'static str,
    workerd: &'static str,
    bubblewrap: &'static str,
    loader: &'static str,
    libraries: &'static str,
    audit_arch: u32,
}

#[cfg(target_arch = "aarch64")]
const PLATFORM: Platform = Platform {
    esbuild: "90bd269553d258e80b19e3ccab4f98f0831f87442a2f056510ce24fd1b425fc2",
    workerd: "37007f28648931403563dbb75c6c784c3be0755d3a8793877c0d7ef33d116b7c",
    bubblewrap: "ff5add553bea12a45c18ebe6c67d3ed637052b869a1ca2fc5d74a6a2e8c5cce6",
    loader: "/lib/ld-linux-aarch64.so.1",
    libraries: "/lib/aarch64-linux-gnu",
    audit_arch: 0xc000_00b7,
};

#[cfg(target_arch = "x86_64")]
const PLATFORM: Platform = Platform {
    esbuild: "e1698a3d5c6c0798fee4fd3b5cc816651f460c63d390a7a26ea4beb0b1884100",
    workerd: "2c950df972c039779162ed3803db9fe3f407b70709db2c9ef5a523b36cac4583",
    bubblewrap: "85580dd52ed366ece8844e90fa75ac7c4de8802963071344e123221fb9f6f11e",
    loader: "/lib64/ld-linux-x86-64.so.2",
    libraries: "/lib/x86_64-linux-gnu",
    audit_arch: 0xc000_003e,
};

fn libraries() -> impl Iterator<Item = PathBuf> {
    std::iter::once(PathBuf::from(PLATFORM.loader)).chain(
        [
            "libc.so.6",
            "libm.so.6",
            "libdl.so.2",
            "librt.so.1",
            "libpthread.so.0",
        ]
        .into_iter()
        .map(|name| Path::new(PLATFORM.libraries).join(name)),
    )
}

const BWRAP: &str = "/usr/bin/bwrap";

pub(super) fn programs(directory: &Path) -> Result<Programs> {
    let esbuild = approve(directory, "esbuild", 16 * 1024 * 1024, PLATFORM.esbuild)?;
    let workerd = approve(directory, "workerd", 192 * 1024 * 1024, PLATFORM.workerd)?;
    if !Path::new(BWRAP).is_file()
        || !libraries().all(|path| {
            path.canonicalize()
                .is_ok_and(|path| path.is_file() && path.ancestors().all(read_only))
        })
    {
        return Err(RunnerError::UnsupportedPlatform);
    }
    approve(
        Path::new("/usr/bin"),
        "bwrap",
        1024 * 1024,
        PLATFORM.bubblewrap,
    )?;
    check_sandbox(&esbuild)?;
    Ok(Programs { esbuild, workerd })
}

fn check_sandbox(program: &Path) -> Result<()> {
    let scratch = Scratch::new()?;
    let source = scratch.dir("source")?;
    let mut launch = command(program, &source, None)?;
    launch.arg("--version").stderr(Stdio::inherit());
    let mut child = launch
        .spawn()
        .map_err(|error| RunnerError::SandboxStartup(error.to_string()))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(RunnerError::SandboxStartup(exit_detail(status))),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            outcome => {
                let _ = child.kill();
                let _ = child.wait();
                let detail = outcome.err().map_or_else(
                    || "startup check timed out".into(),
                    |error| error.to_string(),
                );
                return Err(RunnerError::SandboxStartup(detail));
            }
        }
    }
}

#[cfg(test)]
mod startup_proof {
    use crate::runner::{Runner, RunnerError};
    use std::{env, path::Path};

    #[test]
    #[ignore = "Requires pinned assets and a Docker profile that refuses user namespaces"]
    fn startup_declines_a_missing_namespace_permission() {
        let assets = env::var_os("RUNTAP_TEST_ASSETS").expect("RUNTAP_TEST_ASSETS");
        let profile = tempfile::tempdir().unwrap();
        assert!(matches!(
            Runner::open(Path::new(&assets), profile.path()),
            Err(RunnerError::SandboxStartup(detail)) if detail == "exit 1"
        ));
    }
}

fn approve(directory: &Path, name: &'static str, max_bytes: u64, hash: &str) -> Result<PathBuf> {
    let path = directory
        .join(name)
        .canonicalize()
        .map_err(|_| RunnerError::UnapprovedAsset(name))?;
    if !path.ancestors().all(read_only) {
        return Err(RunnerError::UnapprovedAsset(name));
    }
    pin(&path, name, max_bytes, hash, io::sink())?;
    Ok(path)
}

fn read_only(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut state = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    unsafe {
        libc::statvfs(path.as_ptr(), state.as_mut_ptr()) == 0
            && state.assume_init().f_flag & libc::ST_RDONLY != 0
    }
}

pub(super) fn command(program: &Path, source: &Path, ipc: Option<&Path>) -> Result<Command> {
    let mut command = Command::new(BWRAP);
    let filter = child_filter()?;
    let filter_fd = filter.as_raw_fd();
    command.args([
        "--unshare-user",
        "--unshare-net",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--clearenv",
        "--dev-bind",
        "/dev/null",
        "/dev/null",
        "--dev-bind",
        "/dev/urandom",
        "/dev/urandom",
        "--seccomp",
    ]);
    command.arg(filter_fd.to_string());
    for library in libraries() {
        command.arg("--ro-bind").arg(&library).arg(&library);
    }
    command
        .arg("--ro-bind")
        .arg(program)
        .arg(program)
        .arg("--ro-bind")
        .arg(source)
        .arg(source);
    if let Some(ipc) = ipc {
        command.arg("--ro-bind").arg(ipc).arg(ipc);
    }
    command
        .arg("--chdir")
        .arg(source)
        .arg("--")
        .arg(program)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(move || {
            if libc::close_range(3, u32::MAX, libc::CLOSE_RANGE_CLOEXEC as i32) < 0 {
                return Err(io::Error::last_os_error());
            }
            allow_inherited_fd(filter.as_raw_fd())?;
            super::limit_resources()
        });
    }
    Ok(command)
}

const ARCH: u32 = 4;
const SYSCALL: u32 = 0;
const ARG0_LOW: u32 = 16;
const CLONE_NAMESPACES: u32 = (libc::CLONE_NEWCGROUP
    | libc::CLONE_NEWIPC
    | libc::CLONE_NEWNET
    | libc::CLONE_NEWNS
    | libc::CLONE_NEWPID
    | libc::CLONE_NEWUSER
    | libc::CLONE_NEWUTS) as u32;
const DENY: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;

fn child_filter() -> io::Result<File> {
    let mut policy = vec![
        load(ARCH),
        jump(libc::BPF_JEQ, PLATFORM.audit_arch, 1, 0),
        ret(libc::SECCOMP_RET_KILL_PROCESS),
        load(SYSCALL),
    ];
    #[cfg(target_arch = "x86_64")]
    policy.extend([
        jump(libc::BPF_JSET, 0x4000_0000, 0, 1),
        ret(libc::SECCOMP_RET_KILL_PROCESS),
        jump(libc::BPF_JEQ, libc::SYS_fork as u32, 0, 1),
        ret(DENY),
        jump(libc::BPF_JEQ, libc::SYS_vfork as u32, 0, 1),
        ret(DENY),
    ]);
    for nr in [
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_chroot,
        libc::SYS_open_tree,
        libc::SYS_move_mount,
        libc::SYS_fsopen,
        libc::SYS_fsconfig,
        libc::SYS_fsmount,
        libc::SYS_fspick,
        libc::SYS_mount_setattr,
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
        libc::SYS_io_uring_register,
        libc::SYS_execveat,
    ] {
        policy.extend([jump(libc::BPF_JEQ, nr as u32, 0, 1), ret(DENY)]);
    }
    policy.extend([
        jump(libc::BPF_JEQ, libc::SYS_clone3 as u32, 0, 1),
        ret(libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32),
        jump(libc::BPF_JEQ, libc::SYS_clone as u32, 0, 6),
        load(ARG0_LOW),
        jump(libc::BPF_JSET, CLONE_NAMESPACES, 0, 1),
        ret(DENY),
        jump(libc::BPF_JSET, libc::CLONE_THREAD as u32, 1, 0),
        ret(DENY),
        ret(libc::SECCOMP_RET_ALLOW),
    ]);
    for nr in [libc::SYS_socket, libc::SYS_socketpair] {
        policy.extend([
            jump(libc::BPF_JEQ, nr as u32, 0, 4),
            load(ARG0_LOW),
            jump(libc::BPF_JEQ, libc::AF_UNIX as u32, 1, 0),
            ret(DENY),
            ret(libc::SECCOMP_RET_ALLOW),
        ]);
    }
    policy.push(ret(libc::SECCOMP_RET_ALLOW));
    let fd = unsafe {
        libc::memfd_create(
            c"runtap-guest-seccomp".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    for insn in policy {
        file.write_all(&insn.code.to_ne_bytes())?;
        file.write_all(&[insn.jt, insn.jf])?;
        file.write_all(&insn.k.to_ne_bytes())?;
    }
    file.rewind()?;
    let seals = libc::F_SEAL_SEAL | libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

fn load(offset: u32) -> libc::sock_filter {
    instruction(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, offset, 0, 0)
}

fn ret(result: u32) -> libc::sock_filter {
    instruction(libc::BPF_RET | libc::BPF_K, result, 0, 0)
}

fn jump(op: u32, value: u32, yes: u8, no: u8) -> libc::sock_filter {
    instruction(libc::BPF_JMP | op | libc::BPF_K, value, yes, no)
}

fn instruction(code: u32, k: u32, jt: u8, jf: u8) -> libc::sock_filter {
    libc::sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env, fs,
        io::Read,
        net::TcpListener,
        os::{
            fd::OwnedFd,
            unix::net::{UnixListener, UnixStream},
        },
    };

    #[test]
    #[ignore = "Requires the compiled native witness and the restricted Docker profile"]
    fn startup_stops_a_stalled_probe() {
        let witness = env::var_os("RUNTAP_TEST_WITNESS").expect("RUNTAP_TEST_WITNESS");
        assert!(matches!(
            check_sandbox(Path::new(&witness)),
            Err(RunnerError::SandboxStartup(detail)) if detail == "startup check timed out"
        ));
    }

    #[test]
    #[ignore = "Requires the compiled native witness and the restricted Docker profile"]
    fn native_witness_has_only_its_declared_mounts_and_ipc() {
        let outside = Scratch::new().unwrap();
        let outside_file = outside.path().join("host-data");
        let outside_socket = outside.path().join("other-app.sock");
        fs::write(&outside_file, b"outside canary").unwrap();
        let other_app = UnixListener::bind(&outside_socket).unwrap();
        let control = UnixStream::connect(&outside_socket).unwrap();
        drop(control);
        let _ = other_app.accept().unwrap();
        other_app.set_nonblocking(true).unwrap();
        assert_eq!(fs::read(&outside_file).unwrap(), b"outside canary");
        let outside_descriptor = File::open(&outside_file).unwrap();
        let inherited = unsafe { libc::fcntl(outside_descriptor.as_raw_fd(), libc::F_DUPFD, 256) };
        assert!(inherited >= 256);
        let inherited = unsafe { OwnedFd::from_raw_fd(inherited) };
        let inherited_fd = inherited.as_raw_fd().to_string();
        let _direct_network = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut outside_pid = OutsideProcess(Command::new("/bin/sleep").arg("30").spawn().unwrap());
        let pid = outside_pid.0.id().to_string();

        let witness = env::var_os("RUNTAP_TEST_WITNESS").expect("RUNTAP_TEST_WITNESS");
        for capabilities in ["builder", "runtime"] {
            let scratch = Scratch::new().unwrap();
            let source = scratch.dir("source").unwrap();
            let source_file = source.join("approved.txt");
            fs::write(&source_file, b"approved source").unwrap();
            let ipc = scratch.dir("ipc").unwrap();
            let ipc_mount = (capabilities == "runtime").then_some(ipc.as_path());
            let private_socket = ipc.join("approved.sock");
            let broker = ipc_mount.map(|_| {
                let broker = UnixListener::bind(&private_socket).unwrap();
                broker.set_nonblocking(true).unwrap();
                broker
            });
            let broker_path = if broker.is_some() {
                &private_socket
            } else {
                Path::new("-")
            };
            let mut command = command(Path::new(&witness), &source, ipc_mount).unwrap();
            command
                .env("RUNTAP_WITNESS_ENV", "outside canary")
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .args([&outside_file, &outside_socket])
                .arg(&pid)
                .arg(&inherited_fd)
                .args([source_file.as_path(), broker_path]);
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut child = OutsideProcess(command.spawn().unwrap());
            loop {
                if let Some(status) = child.0.try_wait().unwrap() {
                    assert!(status.success(), "{capabilities}: {status}");
                    break;
                }
                assert!(Instant::now() < deadline, "{capabilities} witness deadline");
                thread::sleep(Duration::from_millis(5));
            }
            if let Some(broker) = broker {
                let (mut client, _) = broker.accept().unwrap();
                client
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut payload = Vec::new();
                client.read_to_end(&mut payload).unwrap();
                assert_eq!(payload, b"runtap-linux-witness\0");
            }
            let mut stdout = Vec::new();
            child
                .0
                .stdout
                .take()
                .unwrap()
                .read_to_end(&mut stdout)
                .unwrap();
            assert_eq!(stdout, b"runtap-linux-witness\0");
            assert_eq!(fs::read(&source_file).unwrap(), b"approved source");
            assert_eq!(
                other_app.accept().unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert!(outside_pid.0.try_wait().unwrap().is_none());
        }
    }

    #[tokio::test]
    #[ignore = "Requires the compiled native witness and the restricted Docker profile"]
    async fn cancellation_reaps_the_isolated_child() {
        use tokio::{io::AsyncReadExt, time::timeout};

        let stage = Scratch::new().unwrap();
        let source = stage.dir("source").unwrap();
        let witness = env::var_os("RUNTAP_TEST_WITNESS").expect("RUNTAP_TEST_WITNESS");
        let mut command = command(Path::new(&witness), &source, None).unwrap();
        command.stdout(Stdio::piped()).arg("wait");
        let mut child = super::super::spawn(command).unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut ready = [0; 5];
        timeout(Duration::from_secs(2), stdout.read_exact(&mut ready))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&ready, b"ready");

        drop(child);
        let mut remainder = Vec::new();
        timeout(Duration::from_secs(2), stdout.read_to_end(&mut remainder))
            .await
            .unwrap()
            .unwrap();
        assert!(remainder.is_empty());
    }

    struct OutsideProcess(std::process::Child);

    impl Drop for OutsideProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
