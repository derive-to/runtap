use std::{env, fs::File, io, io::Read, time::Duration};

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use reqwest::header::{HeaderMap, HeaderValue, USER_AGENT};
use semver::Version;
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};
use url::Url;

use crate::{
    access::{Principal, users::now_secs},
    net::{PublicHttp, check_destination},
};

use super::{HostState, Profile};

const RECORD: &str = "release-check.json";
const FEED_LIMIT: usize = 16 * 1024;
const RECORD_LIMIT: u64 = 32 * 1024;
const DAILY: i64 = 24 * 60 * 60;
const HOURLY: Duration = Duration::from_secs(60 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const FIRST_NOTICE_WAIT: Duration = Duration::from_secs(6);

pub(super) enum Check {
    Pending,
    Ready(Option<Notice>),
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Notice {
    current: String,
    available: String,
    notes: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Releases {
    latest: Option<Release>,
    beta: Option<Release>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Release {
    version: String,
    notes: Option<String>,
}

impl Release {
    fn version(&self) -> Option<Version> {
        Version::parse(&self.version)
            .ok()
            .filter(|version| version.build.is_empty())
    }

    fn notes_url(&self, feed: &Url) -> Option<Url> {
        let url = feed.join(self.notes.as_deref()?).ok()?;
        let mut destination = url.clone();
        destination.set_fragment(None);
        check_destination(feed, &destination).ok()?;
        Some(url)
    }

    fn valid(&self, beta: bool) -> bool {
        self.version()
            .is_some_and(|version| version.pre.is_empty() != beta)
    }
}

impl Releases {
    fn valid(&self) -> bool {
        self.latest
            .as_ref()
            .is_none_or(|release| release.valid(false))
            && self.beta.as_ref().is_none_or(|release| release.valid(true))
    }

    fn notice(&self, feed: &Url, current: &Version) -> Option<Notice> {
        let (version, release) = [
            self.latest.as_ref(),
            self.beta.as_ref().filter(|_| !current.pre.is_empty()),
        ]
        .into_iter()
        .flatten()
        .filter_map(|release| Some((release.version()?, release)))
        .filter(|(version, _)| version.cmp_precedence(current).is_gt())
        .max_by(|(left, _), (right, _)| left.cmp(right))?;
        Some(Notice {
            current: current.to_string(),
            available: version.to_string(),
            notes: release.notes_url(feed).map(Into::into),
        })
    }
}

#[derive(Deserialize, Serialize)]
struct Record {
    feed: String,
    checked_at: i64,
    releases: Releases,
}

impl Record {
    fn load(profile: &Profile, feed: &Url) -> Option<Self> {
        let file = File::open(profile.dir().join(RECORD)).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut data = Vec::new();
        file.take(RECORD_LIMIT + 1).read_to_end(&mut data).ok()?;
        if data.len() as u64 > RECORD_LIMIT {
            return None;
        }
        let record: Self = serde_json::from_slice(&data).ok()?;
        (record.feed == feed.as_str() && record.releases.valid()).then_some(record)
    }

    fn due(&self, now: i64) -> bool {
        self.checked_at == 0 || !(0..DAILY).contains(&now.saturating_sub(self.checked_at))
    }

    async fn save(&self, profile: &Profile) -> io::Result<()> {
        let data = serde_json::to_vec(self)?;
        let profile = profile.clone();
        tokio::task::spawn_blocking(move || profile.write_durable(RECORD, &data))
            .await
            .map_err(io::Error::other)?
    }
    async fn check(
        &mut self,
        profile: &Profile,
        http: &PublicHttp,
        feed: &Url,
        now: i64,
    ) -> io::Result<()> {
        if !self.due(now) {
            return Ok(());
        }
        let previous = self.checked_at;
        self.checked_at = now;
        if let Err(error) = self.save(profile).await {
            self.checked_at = previous;
            return Err(error);
        }
        let Some(releases) = fetch(http, feed).await else {
            eprintln!(
                "runtap: the release feed did not return valid release information; check RUNTAP_RELEASE_FEED"
            );
            return Ok(());
        };
        let previous = std::mem::replace(&mut self.releases, releases);
        if let Err(error) = self.save(profile).await {
            self.releases = previous;
            return Err(error);
        }
        Ok(())
    }
}

async fn fetch(http: &PublicHttp, feed: &Url) -> Option<Releases> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static("Runtap"));
    let reply = timeout(
        REQUEST_TIMEOUT,
        http.get(feed, feed.clone(), headers, FEED_LIMIT),
    )
    .await
    .ok()?
    .ok()?;
    if reply.status != StatusCode::OK {
        return None;
    }
    let releases: Releases = serde_json::from_slice(&reply.body).ok()?;
    releases.valid().then_some(releases)
}

pub(super) struct Worker {
    state: watch::Sender<Check>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Worker {
    pub(super) fn release_waiters(&self) {
        self.state.send_if_modified(|check| {
            if !matches!(check, Check::Pending) {
                return false;
            }
            *check = Check::Ready(None);
            true
        });
    }

    pub(super) async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

fn feed_url(value: &str) -> Option<Url> {
    if value.len() > 2048 {
        return None;
    }
    let url = Url::parse(value).ok()?;
    if url.query().is_some() || check_destination(&url, &url).is_err() {
        return None;
    }
    Some(url)
}

pub(super) fn start(
    profile: &Profile,
    http: &PublicHttp,
) -> Option<(watch::Receiver<Check>, Worker)> {
    if env::var("RUNTAP_NO_UPDATE_CHECK").is_ok_and(|value| {
        let value = value.trim();
        !matches!(value, "" | "0") && !value.eq_ignore_ascii_case("false")
    }) {
        return None;
    }
    let configured = env::var("RUNTAP_RELEASE_FEED").ok()?;
    if configured.trim().is_empty() {
        return None;
    }
    let Some(feed) = feed_url(configured.trim()) else {
        eprintln!(
            "runtap: set RUNTAP_RELEASE_FEED to a public HTTPS URL without credentials or a query to enable update notices"
        );
        return None;
    };
    let current = Version::parse(env!("RUNTAP_VERSION")).ok()?;
    Some(start_for_feed(profile, http, feed, current))
}

fn start_for_feed(
    profile: &Profile,
    http: &PublicHttp,
    feed: Url,
    current: Version,
) -> (watch::Receiver<Check>, Worker) {
    let profile = profile.clone();
    let http = http.clone();
    let (state, receive) = watch::channel(Check::Pending);
    let send = state.clone();
    let (stop, mut shutdown) = oneshot::channel();
    let task = tokio::spawn(async move {
        let mut record = tokio::task::spawn_blocking({
            let profile = profile.clone();
            let feed = feed.clone();
            move || Record::load(&profile, &feed)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| Record {
            feed: feed.to_string(),
            checked_at: 0,
            releases: Releases::default(),
        });
        let mut write_failed = false;
        if let Some(notice) = record.releases.notice(&feed, &current) {
            send.send_replace(Check::Ready(Some(notice)));
        }
        loop {
            let failed = record
                .check(&profile, &http, &feed, now_secs())
                .await
                .is_err();
            if failed && !write_failed {
                eprintln!(
                    "runtap: could not save the update check record; verify write access to the profile"
                );
            }
            write_failed = failed;
            send.send_replace(Check::Ready(record.releases.notice(&feed, &current)));
            tokio::select! {
                _ = &mut shutdown => break,
                _ = sleep(HOURLY) => {}
            }
        }
    });
    (receive, Worker { state, stop, task })
}

#[derive(Serialize)]
struct Status {
    update: Option<Notice>,
}

async fn read_notice(mut state: watch::Receiver<Check>, wait: Duration) -> Option<Notice> {
    let result = timeout(
        wait,
        state.wait_for(|check| matches!(check, Check::Ready(_))),
    )
    .await
    .ok()?
    .ok()?;
    match &*result {
        Check::Ready(notice) => notice.clone(),
        Check::Pending => None,
    }
}

async fn status(
    State(host): State<HostState>,
    actor: Principal,
) -> Result<Json<Status>, StatusCode> {
    let users = host.users().clone();
    let operator = tokio::task::spawn_blocking(move || users.active_user(actor.subject()))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .is_some_and(|user| user.role.manages_instance());
    if !operator {
        return Err(StatusCode::FORBIDDEN);
    }
    let update = match host.updates.clone() {
        Some(state) => read_notice(state, FIRST_NOTICE_WAIT).await,
        None => None,
    };
    Ok(Json(Status { update }))
}

pub(super) fn routes() -> Router<HostState> {
    Router::new().route("/api/self-host/update", get(status))
}

#[cfg(test)]
mod tests;
