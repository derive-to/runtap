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
    },
}

impl Workspace {
    pub(super) async fn read(&self, actor: &AuthorizedAgent, input: Read) -> Reply<Value> {
        let host = &self.host;
        match input {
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
                self.require_editor(actor, &app)?;
                let schedules =
                    crate::jobs::workspace_schedules(host, actor.principal(), &app).await?;
                Ok(
                    json!({"schedules":schedules,"runs_url":format!("{}/apps?app={app}&view=runs",host.origin())}),
                )
            }
            Read::App { app, tool } => {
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
                    let input = catalog::web::Install {
                        entry: app.clone(),
                        id: app.clone(),
                        feed,
                        index_digest: Some(index.digest().to_owned()),
                        origin: None,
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
                    let tool = manifest::tool(&manifest, &name).ok_or_else(ApiError::not_found)?;
                    Ok(json!({"app":app,"installed":installed,"tool":tool.definition}))
                } else {
                    let tools = manifest::tools(&manifest)
                        .map(|t| t.name)
                        .collect::<Vec<_>>();
                    Ok(
                        json!({"app":app,"installed":installed,"tools":tools,"name":manifest["name"],"next":"Use topic app with tool for its input schema. Use runtap_request to request specific tools."}),
                    )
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
