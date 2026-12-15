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
        app: Option<String>,
        schedule: Option<String>,
        after: Option<String>,
    },
    App {
        app: String,
        tool: Option<String>,
        tools: Option<Vec<String>>,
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
            Read::Schedules {
                app,
                schedule,
                after,
            } => {
                let mut page = if let Some(app) = &app
                    && schedule.is_none()
                {
                    let mut page =
                        crate::jobs::workspace_schedules(host, actor, app, after).await?;
                    page["runs_url"] = json!(format!("{}/apps?app={app}&view=runs", host.origin()));
                    page
                } else {
                    crate::jobs::web::workspace_automations(
                        host.clone(),
                        actor.clone(),
                        app,
                        schedule,
                        after,
                    )
                    .await?
                };
                if !host.is_hosted() {
                    page["execution"] = json!(
                        "Local schedules run while this computer is awake and Runtap is running."
                    );
                }
                Ok(page)
            }
            Read::App {
                app,
                tool,
                tools,
                origin,
            } => {
                if tool.is_some() && tools.is_some() {
                    return Err(ApiError(
                        axum::http::StatusCode::BAD_REQUEST,
                        "Specify either tool or tools, not both.",
                    ));
                }
                let requested = app;
                let installed_app = if origin.is_none() {
                    self.installed_app(actor, &requested)?
                } else {
                    None
                };
                let installed = installed_app.is_some();
                let app = installed_app.unwrap_or_else(|| requested.clone());
                let (version, manifest) = if installed {
                    if !host.accounts.can_use(&app, actor.principal())? {
                        return Err(ApiError::not_found());
                    }
                    let (version, manifest) = host.runtime()?.active_manifest(&app)?;
                    (Some(version), manifest)
                } else {
                    let (input, index) =
                        catalog::web::Install::select(host, &app, &app, origin).await?;
                    if input.origin.is_none()
                        && let Some(config) = &index
                            .get(&app)
                            .map_err(|_| ApiError::not_found())?
                            .configuration
                    {
                        return Ok(
                            json!({"app":app,"configuration":config,"next":"Choose the user's HTTPS service origin, then include origin for inspection and installation."}),
                        );
                    }
                    (None, catalog::web::preview(host, &input).await?)
                };
                let resolve = |name: &str| {
                    manifest::tool(&manifest, name).or_else(|| {
                        let (prefix, bare) = name.split_once('.')?;
                        (prefix == requested || prefix == app)
                            .then(|| manifest::tool(&manifest, bare))
                            .flatten()
                    })
                };
                if let Some(names) = tools {
                    if names.is_empty() || names.len() > 20 {
                        return Err(ApiError(
                            axum::http::StatusCode::BAD_REQUEST,
                            "Provide 1–20 tool names in tools.",
                        ));
                    }
                    let mut matched = Vec::new();
                    let mut missing = Vec::new();
                    let mut seen = std::collections::BTreeSet::new();
                    for name in names {
                        let Some(found) = resolve(&name) else {
                            missing.push(name);
                            continue;
                        };
                        if !seen.insert(found.name.to_owned()) {
                            continue;
                        }
                        let mut entry = json!({"tool": found.definition});
                        self.annotate_tool(actor, &app, version.as_deref(), &manifest, &mut entry)?;
                        let mut flat = entry["tool"].take();
                        if let (Some(dest), Some(src)) =
                            (flat.as_object_mut(), entry.as_object_mut())
                        {
                            src.remove("tool");
                            for (k, v) in std::mem::take(src) {
                                dest.entry(k).or_insert(v);
                            }
                        }
                        matched.push(flat);
                    }
                    Ok(json!({
                        "app": app,
                        "installed": installed,
                        "tools": matched,
                        "missing": missing,
                    }))
                } else if let Some(name) = tool {
                    let tool = resolve(&name).ok_or(ApiError(
                        axum::http::StatusCode::BAD_REQUEST,
                        "Tool not found. Omit tool to list this app's tools.",
                    ))?;
                    let mut response =
                        json!({"app":app,"installed":installed,"tool":tool.definition});
                    self.annotate_tool(actor, &app, version.as_deref(), &manifest, &mut response)?;
                    Ok(response)
                } else {
                    let tools: Vec<_> = manifest::tools(&manifest).map(|t| t.name).collect();
                    let mut result = json!({
                        "app": app, "installed": installed, "tools": tools, "name": manifest["name"],
                        "next": "Use topic app with tool for a specific input schema. Use runtap_request with the app ID and only the tool names needed. For source or updates, request action access with edit=true."
                    });
                    let requirements = manifest::Requirements::deserialize(&manifest)
                        .map_err(|_| ApiError::internal())?;
                    let options = requirements.account_free_reads();
                    if !options.is_empty() && options.len() < tools.len() {
                        result["without_account"] = json!(options);
                    }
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

    pub(super) fn annotate_tool(
        &self,
        actor: &AuthorizedAgent,
        app: &str,
        version: Option<&str>,
        manifest: &Value,
        response: &mut Value,
    ) -> Reply<()> {
        use manifest::Connection::*;
        let requirements =
            manifest::Requirements::deserialize(manifest).map_err(|_| ApiError::internal())?;
        let name = response["tool"]["name"]
            .as_str()
            .ok_or_else(ApiError::internal)?
            .to_owned();
        let accounts = &self.host.accounts;
        let preview = requirements.preview(&name);
        let mut permissions = BTreeMap::new();
        for slot in requirements.permitted_accounts(&name) {
            let declaration = &manifest["accounts"][slot];
            let access = if declaration["scope"] == "app" {
                "shared"
            } else {
                "personal"
            };
            let mut details = json!({"access": access});
            if let Some(purpose) = declaration.get("purpose") {
                details["purpose"] = purpose.clone();
            }
            let oauth = &declaration["oauth"];
            if let Some(scopes) = oauth.get("scopes") {
                details["scopes"] = scopes.clone();
            }
            if let Some(optional) = oauth.get("optionalScopes") {
                details["optional_scopes"] = optional.clone();
            }
            permissions.insert(slot, details);
        }
        if !permissions.is_empty() && super::fits(&permissions) {
            response["requested_permissions"] = json!(permissions);
        }
        let personal = requirements.personal_slot(&name);
        let granted = match version {
            Some(version) if preview == Connect || personal.is_some() => {
                accounts.workspace_covers(actor, app, version, &[&name], false)?
            }
            _ => false,
        };
        let mut state = match (preview, version) {
            (Connect, Some(version)) if granted => {
                let states = requirements.resolve(
                    accounts,
                    crate::access::Caller::Agent(actor),
                    app,
                    version,
                    manifest::ConnectionView::Member,
                )?;
                *states.tools.get(&name).ok_or_else(ApiError::internal)?
            }
            (Connect, Some(_)) => MayUse,
            (state, _) => state,
        };
        if granted && let Some(slot) = personal {
            let choices = accounts.agent_account_choices(actor, app, &slot)?;
            if !choices.is_empty() {
                if choices.len() > 1 {
                    if state == MayUse {
                        state = Choose;
                    }
                    response["next"] = json!(
                        "Set account to the requested personal account ID beside tool and input. Ask which one to use if unclear."
                    );
                }
                response["accounts"] = choices
                    .iter()
                    .map(|link| json!({"id":link.id, "label":link.label}))
                    .collect();
            }
        }
        response["account"] = json!(state);
        if matches!(state, NoAccount | Connected | Choose | Shared) {
            return Ok(());
        }
        let origin = self.host.origin();
        if matches!(state, Unavailable | Reconnect) {
            response["setup_url"] = json!(crate::mcp::native::setup_url(origin, app, &name));
            if state == Unavailable && !accounts.workspace_info(actor)?["client"].is_null() {
                response["connection_url"] =
                    json!(crate::mcp::native::connection_url(origin, actor));
                response["next"] = json!(
                    "If needed, the user can connect an account at setup_url and select it for this agent at connection_url."
                );
            } else {
                response["next"] = json!(
                    "Share setup_url if the task needs the user to connect or repair an account."
                );
            }
        }
        if response["tool"]["readOnly"] == true {
            let mut choices = requirements.account_free_reads();
            choices.retain(|candidate| {
                name.split('_')
                    .all(|word| candidate.split('_').any(|other| other == word))
            });
            if !choices.is_empty() {
                response["without_account"] = json!(choices);
                if let [name] = choices.as_slice()
                    && let Some(tool) = manifest::tool(manifest, name)
                    && super::fits(tool.definition)
                {
                    response["alternative"] = tool.definition.clone();
                }
            }
        }
        Ok(())
    }
}
