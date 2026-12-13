use super::{Workspace, author};
use crate::{
    access::AuthorizedAgent,
    apps::manifest,
    catalog,
    service::api::{ApiError, Reply},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(tag = "topic", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Read {
    Starter,
    Sdk {
        section: Option<String>,
    },
    Check {
        files: BTreeMap<String, String>,
        #[serde(default)]
        tests: Vec<author::TestCall>,
    },
    Source {
        app: String,
    },
    Schedules {
        app: String,
    },
    App {
        app: String,
        tool: Option<String>,
        origin: Option<String>,
    },
}

impl Workspace {
    pub(super) async fn read(&self, actor: &AuthorizedAgent, input: Read) -> Reply<Value> {
        let host = &self.host;
        match input {
            Read::Sdk { section } => {
                let mut entries = include_str!("../../../sdk/README.md")
                    .split("\n## ")
                    .filter_map(|part| part.split_once('\n'));
                if let Some(title) = section {
                    let (_, text) = entries
                        .find(|(name, _)| name.eq_ignore_ascii_case(&title))
                        .ok_or(ApiError(
                            axum::http::StatusCode::BAD_REQUEST,
                            "Omit section to list SDK topics.",
                        ))?;
                    Ok(json!({"section":title,"text":text.trim()}))
                } else {
                    Ok(json!({"sections":entries.map(|(title,_)|title).collect::<Vec<_>>()}))
                }
            }
            Read::Starter => Ok(author::guide()),
            Read::Check { files, tests } => author::check(host, files, tests).await,
            Read::Source { app } => {
                self.require_editor(actor, &app)?;
                let summary = host.apps.get(&app)?;
                let base = summary.source_revision.ok_or_else(ApiError::not_found)?;
                let mut files = BTreeMap::new();
                for file in host.apps.source(&app, &base)? {
                    let text = String::from_utf8(file.bytes).map_err(|_| {
                        ApiError(
                            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                            "Use Git for projects with binary files.",
                        )
                    })?;
                    files.insert(file.path, text);
                }
                self.require_editor(actor, &app)?;
                Ok(json!({"app":app,"base":base,"active":summary.active,"files":files}))
            }
            Read::Schedules { app } => {
                let schedules = crate::jobs::workspace_schedules(host, actor, &app).await?;
                Ok(
                    json!({"schedules":schedules,"runs_url":format!("{}/apps?app={app}&view=runs",host.origin())}),
                )
            }
            Read::App { app, tool, origin } => {
                let installed = host.accounts.can_use(&app, actor.principal())?;
                let manifest = if installed {
                    host.runtime()?.active_manifest(&app)?.1
                } else {
                    let feed = if catalog::Catalog::bundled()
                        .map_err(|_| ApiError::internal())?
                        .get(&app)
                        .is_ok()
                    {
                        None
                    } else {
                        Some(catalog::suggested().ok_or_else(ApiError::not_found)?)
                    };
                    let index = catalog::web::catalog(&host.public_http, feed.as_deref()).await?;
                    if origin.is_none()
                        && let Some(config) = &index
                            .get(&app)
                            .map_err(|_| ApiError::not_found())?
                            .configuration
                    {
                        return Ok(
                            json!({"app":app,"configuration":config,"next":"Choose the user's HTTPS service origin, then include origin for inspection and installation."}),
                        );
                    }
                    let input = catalog::web::Install {
                        entry: app.clone(),
                        id: app.clone(),
                        feed,
                        index_digest: Some(index.digest().to_owned()),
                        origin,
                        reviewed: None,
                    };
                    catalog::web::inspect(
                        axum::extract::State(host.clone()),
                        actor.principal().clone(),
                        axum::Json(input),
                    )
                    .await?
                    .0
                };
                if let Some(name) = tool {
                    let tool = manifest::tool(&manifest, &name)
                        .or_else(|| {
                            let bare = name.strip_prefix(&app)?.strip_prefix('.')?;
                            manifest::tool(&manifest, bare)
                        })
                        .ok_or(ApiError(
                            axum::http::StatusCode::BAD_REQUEST,
                            "Tool not found. Omit tool to list this app's tools.",
                        ))?;
                    Ok(json!({"app":app,"installed":installed,"tool":tool.definition}))
                } else {
                    let tools: Vec<_> = manifest::tools(&manifest).map(|t| t.name).collect();
                    let mut result = json!({
                        "app": app, "installed": installed, "tools": tools, "name": manifest["name"],
                        "next": "Use topic app with tool for a specific input schema. Use runtap_request with the app ID and only the tool names needed. For source or updates, request action access with edit=true."
                    });
                    let capabilities: BTreeMap<_, _> = manifest::tools(&manifest)
                        .map(|tool| {
                            let info = ["description", "readOnly", "approval", "approvalPolicy"]
                                .into_iter()
                                .filter_map(|key| {
                                    tool.definition.get(key).map(|value| (key, value))
                                })
                                .collect::<BTreeMap<_, _>>();
                            (tool.name, info)
                        })
                        .collect();
                    if serde_json::to_writer(&mut [0u8; 8192][..], &capabilities).is_ok() {
                        result["capabilities"] = json!(capabilities);
                    }
                    Ok(result)
                }
            }
        }
    }

    pub(super) fn require_editor(&self, actor: &AuthorizedAgent, app: &str) -> Reply<()> {
        if self.host.accounts.workspace_editor(actor, app)? {
            Ok(())
        } else {
            Err(ApiError(
                axum::http::StatusCode::FORBIDDEN,
                "Request access with edit=true from an app editor to maintain this app.",
            ))
        }
    }
}
