use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{self, Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    time::{Duration, Instant},
};

use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use runtap::{
    access::users::now_secs,
    service::{Profile, Result},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Credentials {
    pub(super) access_token: String,
    refresh_token: String,
    expires_at: i64,
}

impl Drop for Credentials {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Saved {
    default_host: Option<String>,
    hosts: BTreeMap<String, Credentials>,
}

impl Saved {
    fn read(profile: &Profile) -> Result<Self> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(profile.dir().join("cli-credentials.json"))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.permissions().mode() & 0o077 != 0
            || metadata.len() > 64 * 1024
        {
            return Err(
                "The CLI credentials file must be a private regular file (mode 0600).".into(),
            );
        }
        let mut bytes = Zeroizing::new(Vec::new());
        file.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn write(&self, profile: &Profile) -> Result<()> {
        let bytes = Zeroizing::new(serde_json::to_vec(self)?);
        profile.write_cli_credentials(&bytes)?;
        Ok(())
    }
}

pub(super) fn origin(value: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "Pass the hosted instance’s HTTPS origin, without a path or any credentials.".into(),
        );
    }
    Ok(url)
}

pub(super) fn target(profile: &Profile, requested: Option<&str>) -> Result<Option<Url>> {
    let host = std::env::var("RUNTAP_HOST").ok().filter(|s| !s.is_empty());
    match requested.or(host.as_deref()) {
        Some("local") => Ok(None),
        Some(value) => origin(value).map(Some),
        None => Saved::read(profile)?
            .default_host
            .as_deref()
            .map(origin)
            .transpose(),
    }
}

pub(super) fn http() -> Result<Client> {
    let mut client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30));
    if let Some(path) = std::env::var_os("RUNTAP_CA_FILE") {
        let root = std::fs::read(path)?;
        client = client.tls_certs_merge([reqwest::Certificate::from_pem(&root)?]);
    }
    Ok(client.build()?)
}

#[derive(Deserialize)]
struct Device {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: u64,
}

pub(super) async fn login(profile: &Profile, origin: Url) -> Result<()> {
    Saved::read(profile)?;
    let client = http()?;
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes).map_err(io::Error::other)?;
    let verifier = Zeroizing::new(hex::encode(*bytes));
    let challenge = hex::encode(Sha256::digest(verifier.as_bytes()));
    let response = client
        .post(origin.join("/api/cli/device/start")?)
        .json(&json!({"challenge":challenge}))
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(format!(
            "The host could not start a CLI sign-in ({}).",
            response.status()
        )
        .into());
    }
    let device: Device = response.json().await?;
    if device.verification_uri != origin.join("/device")?.as_str()
        || !(12..=16).contains(&device.user_code.len())
        || !device
            .user_code
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        || !(1..=600).contains(&device.expires_in)
        || !(1..=15).contains(&device.interval)
    {
        return Err("The host returned an invalid device sign-in.".into());
    }
    let device_code = Zeroizing::new(device.device_code);
    println!("Open {}", device.verification_uri);
    println!("Enter code {}", device.user_code);
    io::stdout().flush()?;
    let deadline = Instant::now() + Duration::from_secs(device.expires_in);
    let request = json!({"device_code": device_code.as_str(), "code_verifier": verifier.as_str()});
    let credentials: Credentials = loop {
        if Instant::now() >= deadline {
            return Err("The sign-in code expired. Run runtap login to start again.".into());
        }
        let response = client
            .post(origin.join("/api/cli/device/token")?)
            .json(&request)
            .send()
            .await;
        let delay = Duration::from_secs(device.interval);
        let response = match response {
            Ok(response) => response,
            Err(error) if error.is_connect() || error.is_timeout() => {
                tokio::time::sleep(delay).await;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        match response.status() {
            StatusCode::OK => break response.json().await?,
            status
                if status == StatusCode::ACCEPTED
                    || status == StatusCode::TOO_MANY_REQUESTS
                    || status.is_server_error() =>
            {
                tokio::time::sleep(delay).await
            }
            StatusCode::FORBIDDEN => return Err("The sign-in request was denied.".into()),
            StatusCode::GONE => {
                return Err("The sign-in code expired. Run runtap login to start again.".into());
            }
            status => {
                return Err(format!("The host could not complete CLI sign-in ({status}).").into());
            }
        }
    };
    let _lock = profile.credential_lock()?;
    let mut saved = Saved::read(profile)?;
    let host = origin.origin().ascii_serialization();
    saved.default_host = Some(host.clone());
    let replaced = saved.hosts.insert(host.clone(), credentials);
    saved.write(profile)?;
    if let Some(previous) = replaced
        && revoke(&client, &origin, &previous).await.is_err()
    {
        eprintln!("Revoke the previous device from Connections → Agents → CLI sign-ins.");
    }
    println!("Signed in to {host}");
    Ok(())
}

pub(super) async fn authorized(
    profile: &Profile,
    origin: &Url,
    client: &Client,
    rejected: Option<&str>,
) -> Result<Credentials> {
    let _lock = profile.credential_lock()?;
    let mut saved = Saved::read(profile)?;
    let host = origin.origin().ascii_serialization();
    let credentials = saved
        .hosts
        .get_mut(&host)
        .ok_or_else(|| sign_in_message(&host))?;
    if credentials.expires_at > now_secs() + 15
        && rejected != Some(credentials.access_token.as_str())
    {
        return Ok(credentials.clone());
    }
    let url = origin.join("/api/cli/refresh")?;
    let refresh_token = credentials.refresh_token.as_str();
    let renew = || async {
        let response = client
            .post(url.clone())
            .json(&json!({"refresh_token":refresh_token}))
            .send()
            .await?;
        if response.status() == StatusCode::OK {
            response.bytes().await.map(Ok)
        } else {
            Ok(Err(response.status()))
        }
    };
    let renewed = match renew().await {
        Err(error)
            if error.is_request() || error.is_timeout() || error.is_body() || error.is_decode() =>
        {
            renew().await?
        }
        result => result?,
    };
    match renewed {
        Ok(body) => {
            let fresh: Credentials = serde_json::from_slice(&body)?;
            *credentials = fresh.clone();
            saved.write(profile)?;
            Ok(fresh)
        }
        Err(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => Err(sign_in_message(&host).into()),
        Err(status) => Err(format!("The host could not renew the CLI sign-in ({status}).").into()),
    }
}

pub(super) async fn request(
    profile: &Profile,
    origin: &Url,
    client: &Client,
    credentials: &mut Credentials,
    build: impl Fn() -> RequestBuilder,
) -> Result<Response> {
    let response = build()
        .bearer_auth(&credentials.access_token)
        .send()
        .await?;
    if response.status() != StatusCode::UNAUTHORIZED {
        return Ok(response);
    }
    *credentials = authorized(profile, origin, client, Some(&credentials.access_token)).await?;
    Ok(build()
        .bearer_auth(&credentials.access_token)
        .send()
        .await?)
}

pub(super) async fn whoami(profile: &Profile, origin: Url) -> Result<()> {
    let http = http()?;
    let mut credentials = authorized(profile, &origin, &http, None).await?;
    let url = origin.join("/api/cli/whoami")?;
    let response = request(profile, &origin, &http, &mut credentials, || {
        http.request(Method::GET, url.clone())
    })
    .await?;
    if !response.status().is_success() {
        return Err(request_error(response.status(), &origin).into());
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&response.json::<Value>().await?)?
    );
    Ok(())
}

pub(super) async fn logout(profile: &Profile, origin: Url) -> Result<()> {
    let _lock = profile.credential_lock()?;
    let mut saved = Saved::read(profile)?;
    let host = origin.origin().ascii_serialization();
    let credentials = saved.hosts.remove(&host);
    if saved.default_host.as_deref() == Some(&host) {
        saved.default_host = None;
    }
    saved.write(profile)?;
    if let Some(credentials) = credentials
        && revoke(&http()?, &origin, &credentials).await.is_err()
    {
        return Err(format!("Removed this device’s saved sign-in for {host}. Revoke the server session in Connections → Agents → CLI sign-ins.").into());
    }
    println!("Signed out of {host}");
    Ok(())
}

async fn revoke(client: &Client, origin: &Url, credentials: &Credentials) -> Result<()> {
    let response = client
        .post(origin.join("/api/cli/logout")?)
        .json(&json!({"refresh_token": credentials.refresh_token}))
        .send()
        .await?;
    if matches!(
        response.status(),
        StatusCode::NO_CONTENT | StatusCode::UNAUTHORIZED
    ) {
        return Ok(());
    }
    Err(format!(
        "The host could not revoke the CLI sign-in ({}).",
        response.status()
    )
    .into())
}

fn sign_in_message(host: &str) -> String {
    format!("Run runtap login --host {host} to sign in.")
}

pub(super) fn request_error(status: StatusCode, origin: &Url) -> String {
    if status == StatusCode::UNAUTHORIZED {
        sign_in_message(&origin.origin().ascii_serialization())
    } else {
        format!("Hosted request returned {status}.")
    }
}
