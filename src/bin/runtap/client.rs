use std::{fs, path::PathBuf, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use clap::Subcommand;
use reqwest::{Client, Method, Response, StatusCode};
use runtap::service::{Connection, Profile, Result};
use serde_json::{Value, json};
use url::Url;

#[derive(Subcommand)]
pub enum AppCommand {
    /// List apps visible to the current identity
    List,
    /// Reserve a new app ID
    Create { id: String },
    /// Copy an app's deployed version or undeployed draft under a new ID
    Copy { id: String, destination: String },
    /// Stage a single-file app, naming the current revision when replacing it
    Stage {
        id: String,
        source: PathBuf,
        #[arg(long)]
        base: Option<String>,
    },
    /// Publish an exact staged revision
    Publish { id: String, revision: String },
    #[command(skip)]
    Checkout {
        id: String,
        directory: PathBuf,
        create: bool,
    },
    /// Package a clean Git checkout for CI staging
    SnapshotGit { directory: PathBuf },
    /// List staged and retained builds
    Versions { id: String },
    /// Select a retained build for activation
    Activate { id: String, digest: String },
    /// Approve the exact staged build shown by a deployment review
    ApproveDeploy { id: String, token: String },
    /// Read one published tool definition, or list the full app manifest
    Tools { id: String, tool: Option<String> },
    /// Call a native tool as the current identity
    Call {
        id: String,
        tool: String,
        #[arg(long, default_value = "{}")]
        input: String,
    },
    /// Start a workflow from a JSON plan, or read an existing run by ID
    Workflow {
        id: String,
        #[arg(long, required_unless_present = "run", conflicts_with = "run")]
        plan: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
    /// List up to 100 schedules, including the latest run IDs
    Schedules {
        id: String,
        /// Continue with the cursor printed after the previous page
        #[arg(long)]
        after: Option<String>,
    },
    /// Read the result of a call that paused for approval
    Approval { id: String },
    /// Approve a pending call when terminal approvals are enabled
    ApproveCall { id: String },
    /// Decline a pending call when terminal approvals are enabled
    DenyCall { id: String },
    /// Print the exact source snapshot, including binary files
    Export { id: String },
    /// Find integrations by name or purpose, including the workspace catalog
    Catalog {
        query: Option<String>,
        #[arg(long)]
        feed: Option<String>,
    },
    /// Install a native app from a reviewed catalog index
    Install(CatalogSelection),
    /// Inspect account permissions and tools without installing
    Inspect(CatalogSelection),
    /// Apply a new catalog release to an exact active build
    Update {
        #[command(flatten)]
        selection: CatalogSelection,
        #[arg(long)]
        active: String,
    },
}

#[derive(clap::Args, serde::Serialize)]
pub struct CatalogSelection {
    entry: String,
    /// Target app ID. Omit for a new installation. For updates, inspect the existing ID.
    id: Option<String>,
    #[arg(long)]
    feed: Option<String>,
    #[arg(long)]
    index_digest: Option<String>,
    #[arg(long)]
    reviewed: Option<String>,
    #[arg(long)]
    origin: Option<String>,
}

impl CatalogSelection {
    fn body(&self) -> Value {
        let mut body = json!(self);
        if self.id.is_none() {
            body["id"] = json!(self.entry);
            body["suggest_id"] = json!(true);
        }
        body
    }
}

pub(super) struct AppClient {
    client: Client,
    origin: Url,
    authentication: Authentication,
}

enum Authentication {
    Local,
    Hosted {
        profile: Profile,
        credentials: super::hosted::Credentials,
    },
}

impl AppClient {
    pub(super) async fn dispatch(mut self, command: AppCommand) -> Result<()> {
        let activation = matches!(
            &command,
            AppCommand::Update { .. }
                | AppCommand::Publish { .. }
                | AppCommand::Checkout { .. }
                | AppCommand::Activate { .. }
        );
        let mut next_after = None;
        let result = self.run(command, &mut next_after).await?;
        println!("{}", serde_json::to_string_pretty(&result)?);
        if let Some(after) = next_after {
            eprintln!("More schedules available. For the next page, set --after {after}");
        }
        if activation && result.get("review").is_some() {
            return Err("Activation review required. Inspect the JSON and use runtap app approve-deploy to confirm.".into());
        }
        Ok(())
    }

    pub(super) async fn hosted(profile: &Profile, origin: Url) -> Result<Self> {
        let client = super::hosted::http()?;
        let credentials = super::hosted::authorized(profile, &origin, &client, None).await?;
        Ok(Self {
            client,
            origin,
            authentication: Authentication::Hosted {
                profile: profile.clone(),
                credentials,
            },
        })
    }

    pub(super) async fn local(connection: Connection) -> Result<Self> {
        let origin = Url::parse(&connection.origin())?;
        let client = connection.client(Duration::from_secs(30))?;
        Ok(Self {
            client,
            origin,
            authentication: Authentication::Local,
        })
    }

    pub(super) async fn whoami(profile: &Profile, target: Option<Url>) -> Result<Value> {
        if let Some(origin) = target {
            return Self::hosted(profile, origin)
                .await?
                .send(Method::GET, &["cli", "whoami"], None)
                .await;
        }
        let mut identity = json!({"mode":"local", "origin":null, "workspace":null});
        if let Some(connection) = profile.connection()?
            && connection.is_ready().await?
        {
            identity["origin"] = connection.origin().into();
            let workspace = Self::local(connection)
                .await?
                .send(Method::GET, &["instance"], None)
                .await?;
            identity["workspace"] = workspace["name"].clone();
        }
        Ok(identity)
    }

    fn endpoint(&self, path: &[&str]) -> Result<Url> {
        let mut url = self.origin.clone();
        url.path_segments_mut()
            .map_err(|_| "Invalid service origin")?
            .clear()
            .push("api")
            .extend(path.iter().copied());
        Ok(url)
    }

    async fn send(&mut self, method: Method, path: &[&str], data: Option<Value>) -> Result<Value> {
        self.request(method, self.endpoint(path)?, data).await
    }

    async fn request(&mut self, method: Method, url: Url, data: Option<Value>) -> Result<Value> {
        let response = self.fetch(method, url, data).await?;
        self.decode(response).await
    }

    async fn fetch(&mut self, method: Method, url: Url, data: Option<Value>) -> Result<Response> {
        let client = &self.client;
        let build = || {
            let request = client.request(method.clone(), url.clone());
            match &data {
                Some(data) => request.json(data),
                None => request,
            }
        };
        match &mut self.authentication {
            Authentication::Hosted {
                profile,
                credentials,
            } => super::hosted::request(profile, &self.origin, client, credentials, build).await,
            Authentication::Local => Ok(build().send().await?),
        }
    }

    async fn decode(&self, response: Response) -> Result<Value> {
        let status = response.status();
        if status == StatusCode::NO_CONTENT
            || (status == StatusCode::ACCEPTED
                && !response
                    .headers()
                    .contains_key(reqwest::header::CONTENT_TYPE))
        {
            return Ok(Value::Null);
        }
        let body = response.json::<Value>().await;
        if status.is_success() {
            return Ok(body?);
        }
        let error = body
            .ok()
            .and_then(|body| body.get("error")?.as_str().map(str::to_owned));
        Err(error
            .unwrap_or_else(|| match self.authentication {
                Authentication::Hosted { .. } => super::hosted::request_error(status, &self.origin),
                Authentication::Local => format!("Local request returned {status}"),
            })
            .into())
    }

    async fn catalog(&mut self, feed: Option<&str>) -> Result<Vec<Value>> {
        let mut url = self.endpoint(&["catalog"])?;
        if let Some(feed) = feed {
            url.query_pairs_mut().append_pair("feed", feed);
        }
        Ok(serde_json::from_value(
            self.request(Method::GET, url, None).await?,
        )?)
    }

    async fn suggested(&mut self) -> Result<Vec<Value>> {
        let mut url = self.endpoint(&["catalog"])?;
        url.set_query(Some("suggested=true"));
        Ok(serde_json::from_value(
            self.request(Method::GET, url, None).await?,
        )?)
    }

    async fn catalog_body(&mut self, selection: CatalogSelection, inspect: bool) -> Result<Value> {
        let mut body = selection.body();
        let pinned = selection.index_digest.is_some();
        if (pinned && selection.feed.is_some()) || (!pinned && !inspect) {
            return Ok(body);
        }
        let mut entries = self.catalog(selection.feed.as_deref()).await?;
        if selection.feed.is_none() && !entries.iter().any(|app| app["id"] == selection.entry) {
            entries = self.suggested().await?;
        }
        let entry = entries.iter().find(|app| app["id"] == selection.entry)
            .ok_or("Integration not found. Run runtap app catalog or specify --feed for a custom catalog.")?;
        if selection.feed.is_none() {
            body["feed"] = entry["feed"].clone();
        }
        if !pinned {
            body["index_digest"] = entry["index_digest"].clone();
        }
        Ok(body)
    }

    async fn run(&mut self, command: AppCommand, next_after: &mut Option<String>) -> Result<Value> {
        match command {
            AppCommand::List => self.send(Method::GET, &["apps"], None).await,
            AppCommand::Create { id } => {
                self.send(Method::POST, &["apps"], Some(json!({"id": id})))
                    .await
            }
            AppCommand::Copy { id, destination } => {
                self.send(
                    Method::POST,
                    &["apps", &id, "copy"],
                    Some(json!({"id": destination})),
                )
                .await
            }
            AppCommand::Stage { id, source, base } => {
                let bytes = fs::read(source)?;
                let input = json!({"revision": base, "files": [{"path":"app.ts", "base64":STANDARD.encode(bytes)}]});
                self.send(Method::PUT, &["apps", &id, "source"], Some(input))
                    .await
            }
            AppCommand::Publish { id, revision } => {
                self.send(
                    Method::POST,
                    &["apps", &id, "deploy"],
                    Some(json!({"revision":revision})),
                )
                .await
            }
            AppCommand::Checkout {
                id,
                directory,
                create,
            } => {
                let input =
                    tokio::task::spawn_blocking(move || super::git::package(&directory)).await??;
                let commit = input["git_commit"].clone();
                let origin = self.origin.origin().ascii_serialization();
                let (method, url) = if create {
                    eprintln!("Creating private app {id} on {origin}");
                    (Method::PUT, self.endpoint(&["apps", &id])?)
                } else {
                    eprintln!("Deploying {id} to {origin}");
                    (Method::POST, self.endpoint(&["apps", &id, "deploy"])?)
                };
                let response = self.fetch(method, url, Some(input)).await?;
                match response.status() {
                    StatusCode::NOT_FOUND if !create => return Err(format!("No editable app named {id}. Check the target or create a private app with runtap deploy --new {id}.").into()),
                    StatusCode::FORBIDDEN if create => return Err("Creating an app requires all-app access and terminal approvals on this device (403).".into()),
                    StatusCode::UNPROCESSABLE_ENTITY | StatusCode::INTERNAL_SERVER_ERROR => {
                        eprintln!("Run runtap check to test the build and migrations locally.");
                    }
                    _ => {}
                }
                let result = self.decode(response).await?;
                if result.get("digest").is_some() && result["git_commit"] != commit {
                    eprintln!("No executable changes. Kept the active build and its schedules.");
                }
                Ok(result)
            }
            AppCommand::SnapshotGit { directory } => super::git::package(&directory),
            AppCommand::Versions { id } => {
                self.send(Method::GET, &["apps", &id, "versions"], None)
                    .await
            }
            AppCommand::Activate { id, digest } => {
                self.send(
                    Method::POST,
                    &["apps", &id, "active"],
                    Some(json!({"digest": digest})),
                )
                .await
            }
            AppCommand::ApproveDeploy { id, token } => {
                self.send(
                    Method::POST,
                    &["apps", &id, "activation-review"],
                    Some(json!({"token": token})),
                )
                .await
            }
            AppCommand::Tools { id, tool } => {
                let mut manifest = self
                    .send(Method::GET, &["apps", &id, "manifest"], None)
                    .await?;
                let Some(name) = tool else {
                    return Ok(manifest);
                };
                manifest["tools"]
                    .as_array_mut()
                    .and_then(|tools| tools.iter_mut().find(|t| t["name"] == name))
                    .map(Value::take)
                    .ok_or_else(|| {
                        format!("Unknown tool. Run runtap app tools {id} to list available names.")
                            .into()
                    })
            }
            AppCommand::Call { id, tool, input } => {
                let mut outcome = self
                    .send(
                        Method::POST,
                        &["apps", &id, "tools", &tool, "dashboard-run"],
                        Some(serde_json::from_str(&input)?),
                    )
                    .await?;
                if outcome["status"] == "completed" {
                    return Ok(outcome["result"].take());
                }
                if let Some(id) = outcome["approval_id"].as_str() {
                    let proposal = self
                        .send(Method::GET, &["mcp", "approvals", id], None)
                        .await?;
                    let mut approval = self.origin.join("/connection")?;
                    approval.query_pairs_mut().append_pair("approval", id);
                    outcome["approval_url"] = json!(approval.as_str());
                    outcome["proposal"] = proposal;
                }
                Ok(outcome)
            }
            AppCommand::Schedules { id, after } => {
                let mut url = self.endpoint(&["apps", &id, "schedules"])?;
                if let Some(after) = after {
                    url.query_pairs_mut().append_pair("after", &after);
                }
                let response = self.fetch(Method::GET, url, None).await?;
                if let Some(cursor) = response.headers().get("x-runtap-next-after") {
                    *next_after = Some(cursor.to_str()?.to_owned());
                }
                self.decode(response).await
            }
            AppCommand::Workflow { id, plan, run } => {
                if let Some(run) = run {
                    return self
                        .send(Method::GET, &["apps", &id, "workflows", &run], None)
                        .await;
                }
                let body: Value =
                    serde_json::from_slice(&fs::read(plan.ok_or("Specify --plan FILE")?)?)?;
                if !matches!(body["run_as"].as_str(), Some("personal" | "app")) {
                    return Err("Choose run_as in your plan. Use personal for your accounts or app for shared accounts.".into());
                }
                self.send(Method::POST, &["apps", &id, "workflows"], Some(body))
                    .await
            }
            AppCommand::Approval { id } => {
                self.send(Method::GET, &["mcp", "approvals", &id], None)
                    .await
            }
            AppCommand::ApproveCall { id } => {
                self.send(
                    Method::POST,
                    &["mcp", "approvals", &id, "approve"],
                    Some(json!({})),
                )
                .await?;
                Ok(json!({"status":"running", "approval_id":id}))
            }
            AppCommand::DenyCall { id } => {
                self.send(Method::POST, &["mcp", "approvals", &id, "deny"], None)
                    .await?;
                Ok(json!({"status":"denied", "approval_id":id}))
            }
            AppCommand::Export { id } => {
                self.send(Method::GET, &["apps", &id, "source"], None).await
            }
            AppCommand::Catalog { feed, query } => {
                let mut entries = self.catalog(feed.as_deref()).await?;
                if feed.is_none() {
                    match self.suggested().await {
                        Ok(more) => entries.extend(more),
                        Err(error) => eprintln!(
                            "Showing built-in apps only. Workspace catalog unavailable. {error}"
                        ),
                    }
                }
                let search = runtap::catalog::search::Query::catalog(
                    query.as_deref().unwrap_or_default(),
                    entries.iter().filter_map(|entry| {
                        Some((
                            entry["id"].as_str()?,
                            entry["title"].as_str()?,
                            entry["category"].as_str(),
                        ))
                    }),
                );
                let mut hits = Vec::new();
                for entry in &mut entries {
                    let names = |field: &str| {
                        entry[field]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                    };
                    let Some((rank, _)) = search.entry(
                        entry["id"].as_str().unwrap_or_default(),
                        entry["title"].as_str().unwrap_or_default(),
                        entry["description"].as_str().unwrap_or_default(),
                        names("capabilities"),
                        names("without_account"),
                    ) else {
                        continue;
                    };
                    if let Some(fields) = entry.as_object_mut() {
                        fields.remove("icon");
                        if search.is_category() {
                            fields.remove("capabilities");
                            fields.remove("without_account");
                        }
                    }
                    hits.push((rank, entry.take()));
                }
                if hits.is_empty()
                    && let Some((id, _)) = search.suggestion(entries.iter().filter_map(|entry| {
                        Some((entry["id"].as_str()?, entry["title"].as_str()?))
                    }))
                    && runtap::apps::valid_app_id(id)
                {
                    eprintln!(
                        "No action matched. Search this catalog for '{id}' to see its tools."
                    );
                }
                Ok(Value::Array(search.ranked(hits)))
            }
            AppCommand::Install(selection) => {
                let body = self.catalog_body(selection, false).await?;
                self.send(Method::POST, &["catalog", "install"], Some(body))
                    .await
            }
            AppCommand::Inspect(selection) => {
                let mut body = self.catalog_body(selection, true).await?;
                let mut manifest = self
                    .send(Method::POST, &["catalog", "inspect"], Some(body.clone()))
                    .await?;
                if let Some(fields) = body.as_object_mut() {
                    fields.remove("suggest_id");
                }
                if let Some(id) = manifest.get("install_id") {
                    body["id"] = id.clone();
                }
                body["reviewed"] = manifest["reviewed"].clone();
                manifest["install"] = body;
                Ok(manifest)
            }
            AppCommand::Update { selection, active } => {
                let mut body = self.catalog_body(selection, false).await?;
                body["active"] = json!(active);
                self.send(Method::POST, &["catalog", "update"], Some(body))
                    .await
            }
        }
    }
}
