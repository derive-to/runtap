#[path = "runtap/client.rs"]
mod client;
#[path = "runtap/diagnostics.rs"]
mod diagnostics;
#[path = "runtap/git.rs"]
mod git;
#[path = "runtap/hosted.rs"]
mod hosted;
#[path = "runtap/project.rs"]
mod project;

use std::{
    net::{Ipv4Addr, SocketAddrV4},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{self, Stdio},
    time::{Duration, Instant},
};

use clap::{Parser, Subcommand};
use runtap::service::{self, Connection, Profile, Result};

#[derive(Parser)]
#[command(
    version = env!("RUNTAP_VERSION"),
    about = "Run apps and connect your tools to AI clients",
    after_help = "Start with runtap start. Run runtap pair for a fresh dashboard link or runtap guide connect for agent setup."
)]
struct Cli {
    #[arg(long, global = true, value_name = "PATH")]
    profile: Option<PathBuf>,
    #[arg(long, global = true, value_name = "local|HTTPS_ORIGIN")]
    host: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, clap::ValueEnum)]
enum Guide {
    Connect,
    Agent,
    Develop,
    Sdk,
    Events,
}

#[derive(Subcommand)]
enum Command {
    /// Create a typed app and initialize its Git repository
    Init {
        id: String,
        /// Include a working dashboard page and persistent record and list tools
        #[arg(long)]
        page: bool,
    },
    /// Read setup, agent, development, SDK and events guides offline
    Guide {
        #[arg(value_enum, default_value = "agent")]
        topic: Guide,
    },
    /// Build the working files and test migrations or a tool in a temporary database
    Check {
        /// Run this tool offline, without accounts or network access
        tool: Option<String>,
        #[arg(long, requires = "tool", value_name = "JSON")]
        input: Option<String>,
    },
    /// Restore bundled SDK types in an app checkout
    Sdk,
    /// Deploy the clean Git checkout to the selected workspace
    Deploy {
        /// Override the default app ID set by runtap init
        id: Option<String>,
        /// Create a private app. Refuse to update an existing app with this ID
        #[arg(long = "new")]
        create: bool,
    },
    /// Author, install and call native apps on the selected workspace
    App {
        #[command(subcommand)]
        command: client::AppCommand,
    },
    /// Sign in to a hosted workspace through your browser
    Login,
    /// Show the selected workspace and current CLI access
    Whoami,
    /// Revoke and remove the current hosted CLI sign-in
    Logout,
    /// Read private trace metadata from the profile's Activity store
    Diagnostics {
        #[command(subcommand)]
        command: diagnostics::Command,
    },
    /// Serve one HTTPS instance behind an edge proxy (or stateless embedded mode)
    Host {
        #[arg(long)]
        origin: Option<String>,
        /// Verify a saved profile and its HTTPS origin without starting the service
        #[arg(long)]
        check: bool,
        #[arg(long, hide = true, requires = "check")]
        retry_install: bool,
        #[arg(long, default_value = "0.0.0.0:8080")]
        bind: SocketAddrV4,
    },
    /// Print the operator's one-use hosted enrollment link
    OperatorInvite {
        #[arg(long, default_value = "Operator")]
        label: String,
    },
    /// Replace the operator key and revoke its existing sessions and agent grants
    OperatorReset,
    /// Serve scoped MCP over stdin and stdout using a running Local profile
    Stdio {
        #[arg(long, default_value = runtap::mcp::STDIO_TOKEN_ENV)]
        token_env: String,
    },
    /// Run the service in the foreground
    Serve {
        #[arg(long, default_value_t)]
        port: u16,
    },
    /// Start the service in the background
    Start {
        #[arg(long, default_value_t)]
        port: u16,
        /// Hold all work in a restored profile until you run resume-restored
        #[arg(long)]
        review_restored: bool,
    },
    /// Resume work after reviewing a restored profile against provider records
    ResumeRestored,
    /// See whether the service is ready
    Status,
    /// Print a new dashboard pairing link
    Pair,
    /// Stop the service and wait until it releases the profile
    Stop,
    /// Stop and start the service in the background
    Restart {
        #[arg(long, default_value_t)]
        port: u16,
    },
}

fn main() -> process::ExitCode {
    if let Err(message) = run(Cli::parse()) {
        if std::env::var_os("RUNTAP_BACKGROUND").is_some() {
            use std::io::Write;
            let _ = writeln!(std::io::stdout(), "Startup error: {message}");
        } else {
            eprintln!("{message}");
        }
        return process::ExitCode::FAILURE;
    }
    process::ExitCode::SUCCESS
}

fn run(cli: Cli) -> Result<()> {
    let (bind, origin) = match cli.command {
        Command::Serve { port } => (SocketAddrV4::new(Ipv4Addr::LOCALHOST, port), None),
        Command::Host {
            origin,
            bind,
            check: false,
            ..
        } => (bind, origin),
        _ => return client(cli),
    };
    if cli.host.is_some() {
        return Err("--host selects a remote workspace. Omit it when starting the daemon.".into());
    }
    if std::env::var_os("RUNTAP_MODE").as_deref() == Some(std::ffi::OsStr::new("embedded")) {
        return service::serve_embedded(bind);
    }
    let origin = match origin {
        Some(origin) => Some(origin),
        None if bind.ip().is_loopback() => None,
        None => return Err("--origin is required when binding a hosted instance.".into()),
    };
    service::serve(Profile::open(cli.profile)?, bind, origin)
}

#[tokio::main(worker_threads = 2)]
async fn client(cli: Cli) -> Result<()> {
    if let Command::App {
        command: client::AppCommand::SnapshotGit { directory },
    } = &cli.command
    {
        println!(
            "{}",
            serde_json::to_string_pretty(&git::package(directory)?)?
        );
        return Ok(());
    }
    match &cli.command {
        Command::Init { id, page } => return project::init(id, *page),
        Command::Guide { topic } => {
            let text = match topic {
                Guide::Connect => include_str!("../../docs/mcp-connections.md"),
                Guide::Agent => include_str!("../../docs/agent.md"),
                Guide::Develop => include_str!("../../docs/develop.md"),
                Guide::Sdk => include_str!("../../sdk/README.md"),
                Guide::Events => include_str!("../../docs/app-events.md"),
            };
            print!("{text}");
            return Ok(());
        }
        Command::Check { tool, input } => {
            return project::check(tool.as_deref(), input.as_deref()).await;
        }
        Command::Sdk => return project::restore_sdk(),
        _ => {}
    }
    let profile = match &cli.command {
        Command::Diagnostics { .. }
        | Command::Host { check: true, .. }
        | Command::Start {
            review_restored: true,
            ..
        }
        | Command::ResumeRestored => Profile::open_existing(cli.profile)?,
        _ => Profile::open(cli.profile)?,
    };
    if cli.host.is_some()
        && !matches!(
            &cli.command,
            Command::App { .. }
                | Command::Deploy { .. }
                | Command::Login
                | Command::Whoami
                | Command::Logout
        )
    {
        return Err("--host applies to app, deploy, login, whoami and logout.".into());
    }
    match cli.command {
        Command::Diagnostics { command } => diagnostics::run(&profile, command),
        Command::Init { .. } | Command::Guide { .. } | Command::Check { .. } | Command::Sdk => {
            unreachable!("offline project command")
        }
        Command::App { command } => dispatch_app(&profile, cli.host.as_deref(), command).await,
        Command::Deploy { id, create } => {
            dispatch_app(
                &profile,
                cli.host.as_deref(),
                project::deployment(id, create)?,
            )
            .await
        }
        Command::Login => {
            let origin = hosted::target(&profile, cli.host.as_deref())?
                .ok_or("Pass --host with the hosted workspace’s HTTPS origin.")?;
            hosted::login(&profile, origin).await
        }
        Command::Whoami => {
            let origin = hosted::target(&profile, cli.host.as_deref())?;
            let identity = client::AppClient::whoami(&profile, origin).await?;
            println!("{}", serde_json::to_string_pretty(&identity)?);
            Ok(())
        }
        Command::Logout => {
            if let Some(origin) = hosted::target(&profile, cli.host.as_deref())? {
                hosted::logout(&profile, origin).await?;
            } else {
                println!("No hosted CLI sign-in.");
            }
            Ok(())
        }
        Command::Host {
            origin,
            check: true,
            retry_install,
            ..
        } => {
            let origin = origin.ok_or("--origin is required with --check.")?;
            profile.check_deployment(&origin, retry_install)
        }
        Command::Host { .. } | Command::Serve { .. } => unreachable!("daemon command"),
        Command::OperatorInvite { label } => operator_invite(&profile, Some(&label)),
        Command::OperatorReset => operator_invite(&profile, None),
        Command::Stdio { token_env } => runtap::mcp::relay(&profile, &token_env).await,
        Command::Start {
            port,
            review_restored,
        } => {
            let _guard = profile.lifecycle_lock()?;
            if review_restored {
                profile.set_local_restore_hold(true)?;
            } else {
                profile.check_mode(None)?;
            }
            start(&profile, port).await
        }
        Command::ResumeRestored => {
            let _guard = profile.lifecycle_lock()?;
            if !profile.local_restore_hold()? {
                return Err("No restored work is on hold.".into());
            }
            profile.check_mode(None)?;
            stop(&profile).await?;
            profile.set_local_restore_hold(false)?;
            start(&profile, 0).await
        }
        Command::Status => status(&profile).await,
        Command::Pair => print_link(await_ready(&profile, None).await?).await,
        Command::Stop => {
            let _guard = profile.lifecycle_lock()?;
            stop(&profile).await
        }
        Command::Restart { port } => {
            let _guard = profile.lifecycle_lock()?;
            profile.check_mode(None)?;
            stop(&profile).await?;
            start(&profile, port).await
        }
    }
}

async fn dispatch_app(
    profile: &Profile,
    host: Option<&str>,
    command: client::AppCommand,
) -> Result<()> {
    let client = match hosted::target(profile, host)? {
        Some(origin) => client::AppClient::hosted(profile, origin).await?,
        None => client::AppClient::local(await_ready(profile, None).await?).await?,
    };
    client.dispatch(command).await
}

fn operator_invite(profile: &Profile, label: Option<&str>) -> Result<()> {
    use runtap::access::users::{Users, now_secs};
    let _guard = profile.lifecycle_lock()?;
    let origin = profile.hosted_origin()?;
    let users = Users::open(profile.dir())?;
    let invite = match label {
        Some(label) => users.provision_operator(label, now_secs())?,
        None => users.reset_operator_sign_in(now_secs())?,
    };
    println!(
        "{origin}/#enroll={}&invite={}",
        invite.subject,
        invite.token.as_str()
    );
    Ok(())
}

const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

async fn start(profile: &Profile, port: u16) -> Result<()> {
    let child = if profile.is_active()? {
        None
    } else {
        Some(
            process::Command::new(std::env::current_exe()?)
                .arg("--profile")
                .arg(profile.dir())
                .args(["serve", "--port", &port.to_string()])
                .process_group(0)
                .stdin(Stdio::null())
                .env("RUNTAP_BACKGROUND", "1")
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?,
        )
    };
    print_link(await_ready(profile, child).await?).await?;
    restore_notice(profile)
}

fn restore_notice(profile: &Profile) -> Result<()> {
    if profile.local_restore_hold()? {
        println!(
            "Restored work is on hold. Have each member check Runs and Automations against provider records before running runtap resume-restored."
        );
    }
    Ok(())
}

async fn print_link(connection: Connection) -> Result<()> {
    let pairing = connection.pair().await?;
    println!("Ready {}", connection.origin());
    println!("Pair {pairing}");
    Ok(())
}

async fn await_ready(profile: &Profile, mut child: Option<process::Child>) -> Result<Connection> {
    if child.is_none() && !profile.is_active()? {
        return Err("Runtap is stopped. Run runtap start in your terminal, then try again.".into());
    }
    let deadline = Instant::now()
        + if child.is_some() {
            Duration::from_secs(25)
        } else {
            CONTROL_TIMEOUT
        };
    while Instant::now() < deadline {
        if let Some(child) = child.as_mut()
            && child.try_wait()?.is_some()
        {
            use std::io::Read;
            let mut output = String::new();
            if let Some(pipe) = child.stdout.take() {
                pipe.take(4096).read_to_string(&mut output)?;
            }
            return Err(output
                .lines()
                .find(|line| line.starts_with("Startup error:"))
                .unwrap_or("Runtap exited before startup. Run runtap serve to check the profile.")
                .to_owned()
                .into());
        }
        if let Some(connection) = profile.connection()?
            && connection.is_ready().await?
        {
            return Ok(connection);
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    Err(
        "Runtap did not respond. Run runtap status in your terminal to check the selected profile."
            .into(),
    )
}

async fn status(profile: &Profile) -> Result<()> {
    profile.check_mode(None)?;
    if let Some(connection) = profile.connection()?
        && connection.is_ready().await?
    {
        println!("Ready {} (pid {})", connection.origin(), connection.pid);
        restore_notice(profile)?;
    } else if profile.is_active()? {
        println!("Starting or stopping");
    } else {
        println!("Stopped");
    }
    Ok(())
}

async fn stop(profile: &Profile) -> Result<()> {
    if profile.is_active()? {
        await_ready(profile, None).await?.stop().await?;
        let deadline = Instant::now() + Duration::from_secs(25);
        while profile.is_active()? {
            if Instant::now() >= deadline {
                return Err("Service is still stopping".into());
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }
    println!("Stopped");
    Ok(())
}
