pub(crate) mod api;
mod control;
mod embedded;
pub(crate) mod events;
mod profile;
mod updates;
pub(crate) mod web;

pub use control::Connection;
pub(crate) use control::LocalCli;
pub use profile::Profile;

use std::{
    io::{self, Write},
    net::SocketAddrV4,
    path::Path,
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Router,
    extract::{DefaultBodyLimit, MatchedPath, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use futures::FutureExt;
use tokio::{net::TcpListener, signal, sync::Notify, time::timeout};

use crate::{
    access::{Accounts, Pairing, hosted, local_routes, oauth::OAuth, users::Users},
    activity::Activity,
    apps::{self, AppStore, runtime::AppRuntime},
    jobs::{JobStore, Scheduler},
    mcp::{self, PublishedTools, StdioBridge},
};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;
pub type HostState = Arc<Host>;

const HTTP_DRAIN: Duration = Duration::from_secs(3);
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(20);

pub struct Host {
    pub(crate) profile: Profile,
    authority: String,
    origin: String,
    stop: Notify,
    pub(crate) restoring: bool,
    scheduler: Option<Scheduler>,
    updates: Option<tokio::sync::watch::Receiver<updates::Check>>,
    users: Arc<Users>,
    pairing: Option<Pairing>,
    pub(crate) accounts: Arc<Accounts>,
    pub(crate) runtime: Option<AppRuntime>,
    pub(crate) apps: AppStore,
    app_lifecycle: [Arc<tokio::sync::Mutex<()>>; 16],
    pub(crate) page_assets: apps::page::PageAssets,
    pub(crate) jobs: Option<JobStore>,
    pub(crate) public_http: crate::net::PublicHttp,
    pub(crate) activity: Activity,
    pub(crate) events: events::EventBus,
}

impl Host {
    pub(crate) async fn lock_app_lifecycle(&self, app: &str) -> tokio::sync::OwnedMutexGuard<()> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        app.hash(&mut hash);
        self.app_lifecycle[hash.finish() as usize % self.app_lifecycle.len()]
            .clone()
            .lock_owned()
            .await
    }

    pub fn profile_dir(&self) -> &Path {
        self.profile.dir()
    }

    pub fn profile_name(&self) -> String {
        self.profile.name()
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub(crate) fn matches_origin(&self, headers: &HeaderMap) -> bool {
        one_header(headers, header::ORIGIN) == Some(self.origin())
    }

    pub(crate) fn users(&self) -> &Arc<Users> {
        &self.users
    }

    pub(crate) fn local_pairing(&self) -> Option<&Pairing> {
        self.pairing.as_ref()
    }

    pub(crate) fn is_hosted(&self) -> bool {
        self.pairing.is_none()
    }

    pub(crate) fn notify(&self, topic: impl Into<String>) {
        self.events.publish(topic);
    }

    fn pairing_url(&self) -> Result<String> {
        let pairing = self
            .local_pairing()
            .ok_or("The service requires hosted sign-in")?;
        Ok(format!("{}/#pair={}", self.origin, pairing.issue()?))
    }
}

pub(crate) fn one_header(headers: &HeaderMap, header: HeaderName) -> Option<&str> {
    let values = headers.get_all(header);
    let mut values = values.iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn authority(address: SocketAddrV4) -> String {
    if address.port() == 80 {
        address.ip().to_string()
    } else {
        address.to_string()
    }
}

pub fn router(state: HostState, routes: Router<HostState>) -> Router {
    let deployment_auth = if state.is_hosted() {
        updates::routes()
    } else {
        local_routes()
    };
    Router::new()
        .route("/", get(web::dashboard))
        .route("/apps", get(web::dashboard))
        .route("/catalog", get(web::dashboard))
        .route("/automations", get(web::dashboard))
        .route("/agents", get(web::dashboard))
        .route("/accounts", get(web::dashboard))
        .route("/activity", get(web::dashboard))
        .route("/approvals", get(web::dashboard))
        .route("/workspace", get(web::dashboard))
        .route("/profile", get(web::dashboard))
        .route("/device", get(web::dashboard))
        .route("/assets/{name}", get(web::asset))
        .route("/health", get(|| async { StatusCode::NO_CONTENT }))
        .route("/ready", get(readiness))
        .merge(hosted::routes())
        .merge(crate::access::cli::routes())
        .merge(deployment_auth)
        .merge(crate::activity::operator_routes())
        .merge(apps::routes())
        .merge(crate::access::web::routes())
        .merge(crate::catalog::routes())
        .merge(crate::activity::routes())
        .merge(crate::jobs::web::routes(state.clone()))
        .merge(crate::jobs::managed_hooks::web::routes())
        .merge(events::routes())
        .layer(middleware::from_fn(dashboard_headers))
        .merge(apps::page::routes())
        .merge(routes)
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), host_boundary))
        .with_state(state)
}

async fn readiness(State(state): State<HostState>) -> StatusCode {
    if state.scheduler.as_ref().is_some_and(Scheduler::ready) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

fn hosted_authority(origin: &str) -> Result<String> {
    let uri = Uri::from_str(origin)?;
    let authority = uri.authority().ok_or("Enter the public HTTPS origin")?;
    if uri.scheme_str() != Some("https")
        || authority.as_str().contains('@')
        || origin != format!("https://{authority}")
        || url::Url::parse(origin)?.origin().ascii_serialization() != origin
    {
        return Err("Use a canonical HTTPS origin without a path or default port".into());
    }
    Ok(authority.to_string())
}

pub fn serve_embedded(bind: SocketAddrV4) -> Result<()> {
    if !bind.ip().is_loopback() || std::env::var_os("RUNTAP_RESTORE_HOLD").is_some() {
        return Err("Embedded mode requires a private, loopback host.".into());
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(embedded::serve(bind, crate::net::PublicHttp::new()?))
}

pub fn serve(profile: Profile, bind: SocketAddrV4, origin: Option<String>) -> Result<()> {
    if let Some(mode) = std::env::var_os("RUNTAP_MODE") {
        if mode != "embedded" {
            return Err("Unknown RUNTAP_MODE.".into());
        }
        return serve_embedded(bind);
    }
    let public = match origin {
        Some(origin) => {
            let authority = hosted_authority(&origin)?;
            Some((origin, authority))
        }
        None if bind.ip().is_loopback() => None,
        None => return Err("Local service must bind to loopback".into()),
    };
    run_daemon(
        &profile,
        serve_instance(
            profile.clone(),
            bind,
            public,
            crate::net::PublicHttp::new()?,
        ),
    )
}

fn run_daemon(profile: &Profile, service: impl Future<Output = Result<()>>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_millis(150);
    let _lease = loop {
        if let Some(lease) = profile.claim()? {
            break lease;
        }
        if profile.connection()?.is_some() || Instant::now() >= deadline {
            return Err(
                "This profile is already running. Use runtap status or runtap start.".into(),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(service)
}

async fn serve_instance(
    profile: Profile,
    bind: SocketAddrV4,
    public: Option<(String, String)>,
    public_http: crate::net::PublicHttp,
) -> Result<()> {
    let new_profile = profile.bind_mode(public.as_ref().map(|(origin, _)| origin.as_str()))?;
    profile.clear_registration()?;
    let terminate = signal::unix::signal(signal::unix::SignalKind::terminate())?;
    let mut bind = bind;
    if public.is_none()
        && bind.port() == 0
        && let Some(port) = profile.local_port()?
    {
        bind.set_port(port);
    }
    let listener = TcpListener::bind(bind).await.map_err(|error| {
        if public.is_none() && error.kind()==io::ErrorKind::AddrInUse {
            io::Error::new(error.kind(),format!("Port {} is busy. Free it or run runtap start --port NUMBER and update any saved callback URLs.",bind.port()))
        } else { error }
    })?;
    let std::net::SocketAddr::V4(address) = listener.local_addr()? else {
        return Err("Expected an IPv4 listener".into());
    };
    let connection = Connection::new(address, &profile);
    let users = Arc::new(Users::open(profile.dir())?);
    if public.is_none() {
        users.prepare_local_operator()?;
    }
    let accounts = Arc::new(Accounts::open(profile.dir())?);
    if let Some(key) = configured_key(public.is_none().then_some(&profile), accounts.has_vault()?)?
    {
        accounts.unlock(key).map_err(vault_error)?;
    }
    let apps = AppStore::open(profile.dir())?;
    accounts.recover_app_claims(|app, stage| apps.discard_interrupted_app(app, stage))?;
    if let Err(error) = apps.clear_interrupted_apps() {
        eprintln!("App publication scratch cleanup failed: {error}");
    }
    let restoring = if public.is_some() {
        std::env::var_os("RUNTAP_RESTORE_HOLD").is_some_and(|hold| !hold.is_empty())
    } else {
        profile.local_restore_hold()?
    };
    let mut activity = Activity::open(profile.dir())?;
    let trace_export = if restoring {
        None
    } else {
        activity.enable_export()
    };
    let runtime = std::env::var_os("RUNTAP_RUNNER_ASSETS")
        .map(|path| {
            AppRuntime::with_client(
                Path::new(&path),
                apps.clone(),
                accounts.clone(),
                public_http.clone(),
            )
        })
        .transpose()?
        .map(|runtime| runtime.with_activity(activity.clone()));
    let event_bus = events::EventBus::new();
    let store = JobStore::open(profile.dir().join("jobs.sqlite"))?.with_events(event_bus.clone());
    store.stop_revoked_work(users.revoked_ids()?, crate::jobs::now_millis())?;
    for app in accounts.pending_app_cleanup()? {
        store.stop_retired_app(&app, crate::jobs::now_millis())?;
        if apps.remove_retired_files(&app).is_ok() {
            accounts.app_cleanup_done(&app)?;
        }
    }
    apps.recover_page_updates(&store)?;
    let runtime = runtime.map(|runtime| runtime.with_jobs(Some(store.clone())));
    let scheduler = if restoring {
        store
            .recover_restored(runtime.as_ref(), crate::jobs::now_millis())
            .await?;
        None
    } else {
        runtime
            .clone()
            .map(|runtime| Scheduler::spawn(store.clone(), runtime))
            .transpose()?
    };
    let oauth = OAuth::new(accounts.clone());
    let (origin, authority, pairing, registration) = match public {
        Some((origin, authority)) => (origin, authority, None, None),
        None => (
            connection.origin(),
            authority(address),
            Some(Pairing::open(profile.dir())?),
            Some(connection),
        ),
    };
    let (updates, update_worker) = if pairing.is_none() && !restoring {
        updates::start(&profile, &public_http).unzip()
    } else {
        (None, None)
    };
    let state = Arc::new(Host {
        page_assets: apps::page::PageAssets::default(),
        app_lifecycle: Default::default(),
        pairing,
        users,
        accounts,
        apps,
        runtime,
        jobs: Some(store),
        public_http,
        activity,
        events: event_bus,
        profile: profile.clone(),
        authority,
        origin,
        stop: Notify::new(),
        restoring,
        scheduler,
        updates,
    });
    let dispatch = Arc::new(PublishedTools::for_host(&state)?);
    if let Some(binding) = new_profile {
        profile.write_durable("instance-mode", binding.as_bytes())?;
    }
    let events = (!restoring).then(|| dispatch.spawn_event_delivery());
    let dashboard_origin: Arc<str> = state.origin().into();
    let mut routes = oauth.routes().merge(mcp::routes(
        state.accounts.clone(),
        dispatch.clone(),
        dashboard_origin.clone(),
    ));
    let stdio = if state.is_hosted() || restoring {
        None
    } else {
        routes = routes.merge(mcp::stdio_grant_routes(state.accounts.clone()));
        Some(StdioBridge::start(
            profile.dir(),
            state.accounts.clone(),
            dispatch,
            dashboard_origin,
        )?)
    };
    let local = if state.is_hosted() {
        None
    } else {
        let socket = control::Socket::bind(&profile)?;
        if profile.local_port()? != Some(address.port()) {
            profile.write_durable("port", address.port().to_string().as_bytes())?;
        }
        Some(socket)
    };
    let _registration = registration
        .as_ref()
        .map(|connection| profile.publish(connection))
        .transpose()?;
    {
        let mut output = io::stdout().lock();
        writeln!(output, "Ready {}", state.origin())?;
        if state.local_pairing().is_some() {
            writeln!(output, "Pair {}", state.pairing_url()?)?;
        }
        output.flush()?;
    }
    let server = router(state.clone(), routes);
    let stopping = shutdown(state.clone(), terminate).shared();
    let tcp = axum::serve(listener, server.clone()).with_graceful_shutdown(stopping.clone());
    let private = async {
        if let Some(socket) = local {
            let router = server
                .merge(control::routes().with_state(state.clone()))
                .layer(middleware::from_fn(control::local_boundary));
            axum::serve(socket, router)
                .with_graceful_shutdown(stopping.clone())
                .await?;
        }
        Ok::<_, io::Error>(())
    };
    let service = async { tokio::try_join!(tcp, private).map(|_| ()) };
    tokio::pin!(service);
    let result: Result<()> = tokio::select! {
        result = &mut service => result.map_err(Into::into),
        _ = stopping.clone() => {
            if let Some(worker) = &update_worker {
                worker.release_waiters();
            }
            match timeout(HTTP_DRAIN, &mut service).await {
                Ok(result) => result.map_err(Into::into),
                Err(_) => Err("Service stopped at the graceful shutdown deadline".into()),
            }
        },
    };
    timeout(SHUTDOWN_BUDGET - HTTP_DRAIN, async {
        if let Some(events) = events {
            events.stop().await;
        }
        if let Some(bridge) = stdio {
            bridge.stop().await;
        }
        if let Some(scheduler) = &state.scheduler {
            scheduler.stop().await;
        }
        if let Some(worker) = update_worker {
            worker.stop().await;
        }
        state.accounts.wait_for_provider_requests().await;
        if let Some(worker) = trace_export {
            worker.stop().await;
        }
    })
    .await
    .map_err(|_| "Background shutdown deadline reached. Check interrupted runs after restart.")?;
    result
}

fn configured_key(
    local: Option<&Profile>,
    initialized: bool,
) -> Result<Option<crate::access::VaultKey>> {
    use std::{
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let path = match (std::env::var_os("RUNTAP_VAULT_KEY_FILE"), local) {
        (Some(path), _) => std::path::PathBuf::from(path),
        (None, Some(profile)) => profile.vault_key(initialized)?,
        (None, None) => return Ok(None),
    };
    let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK)
        .open(&path).map_err(|error|format!("Cannot open the vault key at {}. Restore the original key before starting. {error}",path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.mode() & 0o077 != 0 {
        return Err("The vault key file must be a private regular file".into());
    }
    let mut encoded = zeroize::Zeroizing::new(String::new());
    file.take(256).read_to_string(&mut encoded)?;
    let mut secret = zeroize::Zeroizing::new([0; 32]);
    hex::decode_to_slice(encoded.trim(), &mut *secret)
        .map_err(|_| "The vault key must contain 64 hex digits")?;
    Ok(Some(crate::access::VaultKey::new(secret)))
}

fn vault_error(error: crate::access::AccountError) -> &'static str {
    match error {
        crate::access::AccountError::Cipher => {
            "Cannot unlock the account vault. Restore its original key."
        }
        _ => {
            "Cannot open the account database. Check profile permissions and available disk space."
        }
    }
}

async fn shutdown(state: HostState, mut terminate: signal::unix::Signal) {
    tokio::select! {
        _ = state.stop.notified() => {}
        _ = terminate.recv() => {}
        _ = signal::ctrl_c() => {}
    }
    state.events.close();
    if let Some(scheduler) = &state.scheduler {
        scheduler.request_stop();
    }
}

async fn host_boundary(State(state): State<HostState>, request: Request, next: Next) -> Response {
    if one_header(request.headers(), header::HOST) != Some(state.authority.as_str()) {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    if state.restoring && !allowed_during_restore(&request) {
        return api::ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "This action is on hold until the operator resumes the restored instance.",
        )
        .into_response();
    }
    state.activity.request(request, next).await
}

fn allowed_during_restore(request: &Request) -> bool {
    let Some(route) = request.extensions().get::<MatchedPath>() else {
        return false;
    };
    let path = route.as_str();
    match *request.method() {
        Method::GET | Method::HEAD => match path {
            "/mcp" | "/api/apps/{app}/accounts/{slot}/authorize" => false,
            "/api/catalog" => request.uri().query() == Some("feed=local"),
            _ => !path.starts_with("/api/webhooks/"),
        },
        Method::POST => matches!(
            path,
            "/api/pair" | "/api/sign-in" | "/api/enroll" | "/api/sso/start" | "/api/sso/callback"
        ),
        Method::PUT => path == "/api/members/{id}/apps/{app}",
        Method::PATCH => path == "/api/apps/{id}/schedules/{schedule}",
        Method::DELETE => matches!(
            path,
            "/api/session"
                | "/api/members/{id}"
                | "/api/cli/sessions/{id}"
                | "/api/mcp/grants/{id}"
                | "/api/mcp/approval-rules/{id}"
                | "/api/oauth/clients/{id}"
                | "/api/apps/{id}/jobs/{job}"
                | "/api/apps/{id}/schedules/{schedule}"
                | "/api/apps/{id}/workflows/{workflow}"
                | "/api/apps/{id}/workflow-runs/{run}"
                | "/api/apps/{id}/webhooks/{webhook}"
        ),
        _ => false,
    }
}

async fn dashboard_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    for (name, value) in [
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

#[cfg(test)]
pub(crate) fn hosted_test_state(
    profile: Profile,
    accounts: Arc<Accounts>,
    users: Arc<Users>,
    public_http: crate::net::PublicHttp,
    assets: Option<&Path>,
    origin: &str,
) -> HostState {
    let apps = AppStore::open(profile.dir()).unwrap();
    let runtime = assets.map(|path| {
        AppRuntime::open(path, apps.clone(), accounts.clone())
            .unwrap()
            .with_fixture_http(public_http.clone())
    });
    Arc::new(Host {
        page_assets: apps::page::PageAssets::default(),
        app_lifecycle: Default::default(),
        pairing: None,
        users,
        apps,
        activity: Activity::open(profile.dir()).unwrap(),
        events: events::EventBus::new(),
        accounts,
        runtime,
        jobs: None,
        public_http,
        profile,
        authority: origin
            .parse::<Uri>()
            .unwrap()
            .authority()
            .unwrap()
            .to_string(),
        origin: origin.into(),
        stop: Notify::new(),
        restoring: false,
        scheduler: None,
        updates: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocking_request_keeps_the_profile_leased_after_the_server_drops_its_state() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::open(Some(directory.path().join("profile"))).unwrap();
        let worker = profile.clone();
        let (sent, received) = std::sync::mpsc::channel();
        run_daemon(&profile, async move {
            tokio::task::spawn_blocking(move || sent.send(worker.is_active().unwrap()).unwrap());
            Ok(())
        })
        .unwrap();
        assert!(received.try_recv().unwrap());
        assert!(profile.claim().unwrap().is_some());
    }
}

#[cfg(test)]
mod catalog_fixture;
