mod author;
mod read;
mod review;
pub(crate) use review::Workspace;
pub(super) use review::routes;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use rmcp::{
    ErrorData,
    model::{JsonObject, Tool, ToolAnnotations},
};
use serde_json::{Value, json};

use super::{Mcp, outside_grant};
use crate::{
    access::{AppAccess, AuthorizedAgent},
    catalog,
    service::api::{ApiError, Reply},
};

pub(super) const REQUEST: &str = "runtap_request";
pub(super) const STATUS: &str = "runtap_status";
pub(super) const CALL: &str = "runtap_call";
pub(super) const READ: &str = "runtap_read";
pub(super) const SEARCH: &str = "runtap_search";

pub(super) fn definitions() -> Vec<Tool> {
    let call_item = json!({
        "type":"object",
        "required":["tool"],
        "additionalProperties":false,
        "properties":{
            "tool":{"type":"string"},
            "input":{"type":"object"},
            "account":{"type":"string","description":"Personal account ID from the tool's accounts. If several are allowed, use the requested identity or ask. Never guess."}
        }
    });
    let call = json!({
        "tool":{"type":"string"},
        "input":{"type":"object"},
        "account":{"type":"string","description":"Personal account ID from the tool's accounts. If several are allowed, use the requested identity or ask. Never guess."},
        "calls":{"type":"array","minItems":1,"maxItems":MAX_BATCH_CALLS,"items":call_item,"description":"Run up to 16 calls concurrently in one round-trip. Omit tool/input/account when using calls."}
    });
    let describe = |name: &'static str,
                    text: &'static str,
                    properties: Value,
                    required: Vec<&str>,
                    read_only: bool| {
        let schema = json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
        Tool::new(name, text, Arc::new(schema.as_object().unwrap().clone()))
            .annotate(ToolAnnotations::new().read_only(read_only))
    };
    vec![
        search_tool(),
        describe(
            READ,
            "Find automations across agents with topic schedules. Also inspect tools, get a dashboard starter or SDK examples, test files and read approved source.",
            json!({
                "topic":{"type":"string","enum":["app","starter","sdk","check","source","schedules"]},
                "schedule":{"type":"string","description":"For schedules, omit app to list ongoing work or give a schedule ID for step outcomes. App alone includes cancelled schedules."},
                "after":{"type":"string","description":"Continue schedules from next_after with the same filters."},
                "origin":{"type":"string","description":"For app with configuration, supply the service origin."},
                "section":{"type":"string","description":"SDK title. Omit to list."},
                "app":{"type":"string"},"tool":{"type":"string","description":"For topic app, omit for a capability and approval overview. Specify one tool only when you need its input schema."},
                "tools":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"string"},"description":"For topic app, inspect up to 20 tool schemas in one call (bare name or app.tool)."},
                "files":{"type":"object","additionalProperties":{"type":"string"},"description":"Complete text files for check."},
                "tests":{"type":"array","maxItems":8,"items":{"type":"object","required":["tool","input"],"properties":{"tool":{"type":"string"},"input":{}}},"description":"Check in order on one disposable database. No accounts or network."}
            }),
            vec!["topic"],
            true,
        ),
        describe(
            REQUEST,
            "For access, request all needed app.tool names together for one review link. Includes installation if needed. Use install for a custom ID or origin. Also handles deployment and workflows. If pending, end your turn with approval_url.",
            json!({
                "action":{"type":"string","enum":["install","access","deploy","workflow","control"]},
                "app":{"type":"string","description":"Required except for access by app.tool."},
                "tools":{"type":"array","items":{"type":"string"},"maxItems":64,"description":"For access omit app and use ['app.tool','other.tool'] across up to four apps. With app use bare names. Include the tools you will call after deploy to review them in the same step."},
                "edit":{"type":"boolean","description":"Access only. Maintain source and shared schedules."},
                "files":{"type":"object","additionalProperties":{"type":"string"},"description":"Deploy app.ts and optional page.html after runtap_read starter and check."},
                "base":{"type":"string","description":"Update with base from runtap_read source."},
                "schedule":{"type":"string","description":"Schedule ID for control."},
                "command":{"type":"string","enum":["run","pause","resume","cancel"]},
                "plan":{"type":"object","description":"Edit in place with {schedule:id,cron:{expression:'0 9 * * MON',timezone:'UTC'}}. Send only changed name, timing, accounts or full steps. Create with name, cron or every_seconds, run_as:'personal' ('app' only for shared work) and steps:[{app_id,tool,input},{app_id,tool,input,from_previous:{field:'/key'}}]. Include app in steps. Use accounts:{app_id:account_id} to choose or repair a personal identity. For one run replace name and timing with due_at (Unix ms)."},
                "entry":{"type":"string","description":"Catalog ID when different from app ID."},
                "origin":{"type":"string","description":"Configurable service origin."}
            }),
            vec!["action"],
            false,
        ),
        describe(
            STATUS,
            "Check a request after the user responds. Do not poll pending decisions.",
            json!({"request_id":{"type":"string"}}),
            vec!["request_id"],
            true,
        ),
        describe(
            CALL,
            "Run a granted app.tool (read or write) or up to 16 concurrent calls.",
            call,
            vec![],
            false,
        ),
    ]
}

pub(super) const MAX_BATCH_CALLS: usize = 16;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Call {
    pub tool: String,
    pub account: Option<String>,
    #[serde(default)]
    pub input: JsonObject,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BatchCall {
    pub calls: Vec<Call>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
pub(super) enum CallRequest {
    Single(Call),
    Batch(BatchCall),
}

const INLINE_TOOL_BYTES: usize = 2048;
const MAX_QUERY: usize = 64 + 1 + 128;

fn search_tool() -> Tool {
    let schema = json!({
        "type":"object", "additionalProperties":false,
        "properties":{"query":{"type":"string","maxLength":MAX_QUERY,"description":"Integration, keywords or app.tool. Omit to browse."},"after":{"type":"string","maxLength":160,"description":"Continue from next_after with the same query."}}
    });
    Tool::new(
        SEARCH,
        "Search by integration, task or app.tool for available tools and small input schemas. Omit query only to browse the workspace.",
        Arc::new(schema.as_object().unwrap().clone()),
    )
    .annotate(ToolAnnotations::new().read_only(true))
}

fn installations<'a>(entries: &'a BTreeMap<String, String>, entry: &str) -> Vec<&'a str> {
    entries
        .iter()
        .filter_map(|(id, source)| (source == entry).then_some(id.as_str()))
        .collect()
}

impl Workspace {
    pub(super) fn title(&self) -> Option<String> {
        let name = self.host.users().workspace_identity().ok()?.name;
        (name != "Runtap").then(|| format!("Runtap · {name}"))
    }

    fn catalog_entries(&self, visible: &[AppAccess]) -> Reply<BTreeMap<String, String>> {
        let suggested = catalog::suggested();
        let bundled = catalog::Catalog::bundled().map_err(|_| ApiError::internal())?;
        let mut sources = BTreeMap::new();
        for entry in bundled.entries() {
            let files = bundled
                .bundled_source(&entry.id)
                .map_err(|_| ApiError::internal())?;
            sources.insert(crate::apps::source_digest(&files, None)?, &entry.id);
        }
        let mut entries = BTreeMap::new();
        for access in visible {
            let Ok(summary) = self.host.apps.get(&access.id) else {
                continue;
            };
            if let Some(release) = summary.catalog {
                if Some(&release.feed) == suggested.as_ref() {
                    entries.insert(access.id.clone(), release.entry);
                }
            } else if summary.copied_from.is_none()
                && let Some(active) = summary.active
                && let Some(entry) = sources.get(&active.source_revision)
            {
                entries.insert(access.id.clone(), (*entry).clone());
            }
        }
        Ok(entries)
    }

    fn installed_app(&self, actor: &AuthorizedAgent, app: &str) -> Reply<Option<String>> {
        if self.host.accounts.can_use(app, actor.principal())? {
            return Ok(Some(app.to_owned()));
        }
        let visible = self.host.accounts.native_apps(actor.principal())?;
        let entries = self.catalog_entries(&visible)?;
        match installations(&entries, app).as_slice() {
            [] => Ok(None),
            [id] => Ok(Some((*id).to_owned())),
            _ => Err(ApiError(
                axum::http::StatusCode::BAD_REQUEST,
                "Multiple installations match. Search and choose an installed app ID.",
            )),
        }
    }
}

impl Mcp {
    pub(super) fn workspace(&self, actor: &AuthorizedAgent) -> Result<&Workspace, ErrorData> {
        if !self
            .accounts
            .workspace_allowed(actor)
            .map_err(|_| outside_grant())?
        {
            return Err(outside_grant());
        }
        self.dispatch.workspace.as_deref().ok_or_else(outside_grant)
    }

    pub(super) async fn read_workspace(
        &self,
        actor: &AuthorizedAgent,
        args: JsonObject,
    ) -> Result<Value, ErrorData> {
        let workspace = self.workspace(actor)?;
        let hint = match args.get("topic").and_then(Value::as_str) {
            Some("app") => "Provide app, optionally tool or tools (up to 20) and origin.",
            Some("check") => {
                "Provide files as a path-to-text object and optional tests with tool and input."
            }
            Some("source") => "Provide only topic and app.",
            Some("schedules") => {
                "Omit app to list ongoing work. Use schedule for the last run, or after to continue a list."
            }
            Some("starter") => "Provide only topic starter.",
            Some("sdk") => "Provide topic sdk and an optional section title.",
            _ => "Choose topic app, starter, sdk, check, source or schedules.",
        };
        let read = serde_json::from_value(Value::Object(args))
            .map_err(|_| ErrorData::invalid_params(hint, None))?;
        workspace
            .read(actor, read)
            .await
            .map_err(|e| ErrorData::invalid_params(e.1, None))
    }

    pub(super) async fn request_workspace(
        &self,
        actor: &AuthorizedAgent,
        args: JsonObject,
    ) -> Result<Value, ErrorData> {
        let workspace = self.workspace(actor)?;
        let action = args.get("action").and_then(Value::as_str);
        if action == Some("access") && !args.contains_key("app") {
            let invalid = || {
                ErrorData::invalid_params(
                    "For access without app use only action and tools, with 1–64 app.tool names across up to four apps.",
                    None,
                )
            };
            let tools = args
                .get("tools")
                .and_then(Value::as_array)
                .filter(|t| args.len() == 2 && (1..=64).contains(&t.len()))
                .ok_or_else(invalid)?;
            let mut apps = BTreeMap::<_, BTreeSet<_>>::new();
            for name in tools {
                let (app, tool) = name
                    .as_str()
                    .and_then(|s| s.split_once('.'))
                    .filter(|(app, tool)| crate::apps::valid_app_id(app) && !tool.is_empty())
                    .ok_or_else(invalid)?;
                apps.entry(app).or_default().insert(tool.to_owned());
            }
            if apps.len() > 4 {
                return Err(invalid());
            }
            let mut receipts = Vec::new();
            for (app, tools) in apps {
                let proposal = review::Proposal::Access {
                    app: app.to_owned(),
                    tools: tools.into_iter().collect(),
                    edit: false,
                };
                receipts.push(match workspace.propose(actor, proposal).await {
                    Ok(receipt) => receipt,
                    Err(error) => json!({"app":app,"status":"failed","error":error.1}),
                });
            }
            return Ok(workspace.receipts(receipts));
        }
        let hint = match action {
            Some("workflow") => "Provide only action, app and plan. Put tools inside plan.steps.",
            Some("deploy") => {
                "Provide app and files including app.ts. Include base for updates and tools for interactive access."
            }
            Some("control") => {
                "Provide app, schedule ID and command (run, pause, resume or cancel)."
            }
            Some("install") => {
                "Provide app and optional tools, entry and origin. Use bare tool names."
            }
            Some("access") => {
                "Provide app and an array of bare tool names or edit=true for maintenance."
            }
            _ => "Choose action install, access, deploy, workflow or control and provide app.",
        };
        let proposal = serde_json::from_value(Value::Object(args))
            .map_err(|_| ErrorData::invalid_params(hint, None))?;
        workspace
            .propose(actor, proposal)
            .await
            .map_err(|e| ErrorData::invalid_params(e.1, None))
    }

    pub(super) fn workspace_status(
        &self,
        actor: &AuthorizedAgent,
        args: JsonObject,
    ) -> Result<Value, ErrorData> {
        let id = args
            .get("request_id")
            .and_then(Value::as_str)
            .filter(|_| args.len() == 1)
            .ok_or_else(|| ErrorData::invalid_params("Provide request_id.", None))?;
        self.workspace(actor)?
            .statuses(actor, id)
            .map_err(|e| ErrorData::invalid_params(e.1, None))
    }

    pub(super) async fn search_workspace(
        &self,
        actor: &AuthorizedAgent,
        args: JsonObject,
    ) -> Result<Value, ErrorData> {
        let workspace = self.workspace(actor)?;
        let host = &workspace.host;
        #[derive(serde::Deserialize, Default)]
        #[serde(default, deny_unknown_fields)]
        struct Search {
            query: String,
            after: String,
        }
        let Search { query, after } = serde_json::from_value(Value::Object(args))
            .ok()
            .filter(|s: &Search| s.query.chars().count() <= MAX_QUERY && s.after.len() <= 160)
            .ok_or_else(|| {
                ErrorData::invalid_params("Provide a short query and optional after cursor.", None)
            })?;
        let mut catalogs = Vec::new();
        let mut unavailable = false;
        for feed in std::iter::once(None).chain(catalog::suggested().map(Some)) {
            match catalog::web::catalog(&host.public_http, feed.as_deref()).await {
                Ok(index) => catalogs.push(index),
                Err(_) => unavailable = true,
            }
        }
        let accessible = self
            .accounts
            .native_apps(actor.principal())
            .map_err(|_| outside_grant())?;
        let listings = || catalogs.iter().flat_map(|index| index.entries());
        let search = catalog::search::Query::catalog(
            &query,
            accessible
                .iter()
                .map(|app| {
                    (
                        app.id.as_str(),
                        app.name.as_deref().unwrap_or_default(),
                        None,
                    )
                })
                .chain(listings().map(|entry| {
                    (
                        entry.id.as_str(),
                        entry.title.as_str(),
                        entry.category.as_deref(),
                    )
                })),
        );
        let dotted = query.trim().split_once('.');
        let qualified = search.qualified;
        let browse = search.browse();
        let exact = qualified
            .is_some_and(|(id, _)| accessible.iter().any(|app| app.id.eq_ignore_ascii_case(id)));
        let entries = if browse
            || qualified
                .is_some_and(|(id, _)| !listings().any(|entry| entry.id.eq_ignore_ascii_case(id)))
        {
            BTreeMap::new()
        } else {
            workspace
                .catalog_entries(&accessible)
                .map_err(|e| ErrorData::internal_error(e.1, None))?
        };
        let include = |id: &str| {
            id > after.as_str()
                && qualified.is_none_or(|(app, _)| {
                    id.eq_ignore_ascii_case(app)
                        || !exact
                            && entries
                                .get(id)
                                .is_some_and(|entry| entry.eq_ignore_ascii_case(app))
                })
        };
        let mut results = Vec::new();
        for index in &catalogs {
            for entry in index.entries() {
                if qualified.is_some() && entries.get(&entry.id) == Some(&entry.id) {
                    continue;
                }
                let Some((rank, tools)) = search.entry(
                    &entry.id,
                    &entry.title,
                    &entry.description,
                    entry.capabilities.iter().map(String::as_str),
                    entry.without_account.iter().map(String::as_str),
                ) else {
                    continue;
                };
                let mut result = json!({
                    "id": entry.id, "title": entry.title, "description": entry.description
                });
                if search.is_category() {
                    result["category"] = json!(entry.category);
                    result["tools"] = json!([]);
                } else if !browse {
                    if !search.unknown_app && entries.get(&entry.id) != Some(&entry.id) {
                        let same_id = accessible.iter().any(|app| app.id == entry.id);
                        match installations(&entries, &entry.id).as_slice() {
                            [] if same_id => {
                                result["request"] = json!({"action":"install","app":entry.id})
                            }
                            [] => {}
                            [id] => result["request"] = json!({"action":"access","app":id}),
                            ids => result["installations"] = json!(ids),
                        }
                    }
                    result["tools"] = json!(tools);
                    if !entry.without_account.is_empty() {
                        result["without_account"] = json!(entry.without_account);
                    }
                    if let Some(configuration) = &entry.configuration {
                        result["configuration"] = json!(configuration);
                    }
                }
                results.push((rank, result));
            }
        }
        let mut results = search.ranked(results);
        results.retain(|row| row["id"].as_str().is_some_and(include));
        let mut ids = results
            .iter()
            .filter_map(|row| row["id"].as_str())
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let mut unreadable = BTreeSet::new();
        let mut installed = Vec::new();
        let mut matched_tools = BTreeMap::new();
        let mut preview = None;
        for app in accessible {
            if !include(&app.id) {
                continue;
            }
            if search.is_category() {
                if !entries
                    .get(&app.id)
                    .is_some_and(|id| search.category_ids.contains(id))
                {
                    continue;
                }
            } else if !browse {
                let name = format!(
                    "{} {} {}",
                    app.id,
                    app.name.as_deref().unwrap_or_default(),
                    entries.get(&app.id).map(String::as_str).unwrap_or_default()
                );
                let active = match host.apps.active_manifest::<Value>(&app.id) {
                    Ok(active) => active,
                    Err(_) if qualified.is_some() => {
                        return Err(ErrorData::internal_error(
                            "Cannot inspect the installed app. Retry the search.",
                            None,
                        ));
                    }
                    Err(_) => {
                        unreadable.insert(app.id.clone());
                        None
                    }
                };
                let mut tools = Vec::new();
                if let Some((digest, manifest)) = active {
                    let definitions = crate::apps::manifest::tools(&manifest);
                    if let Some((_, key)) = qualified {
                        if let Some(tool) =
                            catalog::search::exact_tool(key, definitions.map(|t| t.name))
                        {
                            tools.push(tool.to_owned());
                        }
                    } else {
                        for tool in definitions {
                            let description =
                                tool.definition["description"].as_str().unwrap_or_default();
                            if search.matches(&name, tool.name, description, tool.read_only()) {
                                tools.push(tool.name.to_owned());
                            }
                        }
                        if tools.is_empty()
                            && !search.unknown_app
                            && let Some(entry) = entries.get(&app.id)
                            && let Some(hit) = results.iter().find(|row| row["id"] == *entry)
                            && let Some([tool]) = hit["tools"].as_array().map(Vec::as_slice)
                            && let Some(tool) = tool.as_str()
                            && crate::apps::manifest::tool(&manifest, tool).is_some()
                        {
                            tools.push(tool.to_owned());
                        }
                    }
                    if !tools.is_empty() && matched_tools.is_empty() && after.is_empty() {
                        preview = Some((digest, manifest));
                    }
                }
                if tools.is_empty()
                    && !ids.contains(&app.id)
                    && (qualified.is_some() || !search.matches(&name, "", "", true))
                {
                    continue;
                }
                matched_tools.insert(app.id.clone(), tools);
            }
            ids.insert(app.id.clone());
            installed.push(app.id);
        }
        let next_after = (ids.len() > 30).then(|| ids.iter().nth(29).unwrap());
        let visible = |id: &str| next_after.is_none_or(|end| id <= end.as_str());
        results.retain(|row| row["id"].as_str().is_some_and(visible));
        installed.retain(|id| visible(id));
        matched_tools.retain(|id, _| visible(id));
        let (mut granted, _) = self
            .accounts
            .agent_scope(actor)
            .map_err(|_| outside_grant())?;
        let mut needs_review = BTreeSet::new();
        granted.retain(|tool| !search.is_category() && installed.binary_search(&tool.app).is_ok());
        let mut unverified = unreadable
            .iter()
            .filter(|id| installed.binary_search(id).is_ok())
            .cloned()
            .collect::<BTreeSet<_>>();
        for app in granted.iter().map(|t| &t.app).collect::<BTreeSet<_>>() {
            if unverified.contains(app) {
                continue;
            }
            let Ok(active) = host.apps.active_digest(app) else {
                unverified.insert(app.clone());
                continue;
            };
            if installed.len() == 1
                && let Some((digest, _)) = &preview
                && active.as_ref() != Some(digest)
            {
                return Err(ErrorData::internal_error(
                    "The app changed. Retry the search.",
                    None,
                ));
            }
            if let Some(version) = active {
                match self.accounts.check_workspace_version(actor, app, &version) {
                    Ok(()) => continue,
                    Err(crate::access::AccountError::Forbidden) => {}
                    Err(_) => {
                        unverified.insert(app.clone());
                        continue;
                    }
                }
            }
            needs_review.insert(app.clone());
        }
        granted.retain(|tool| {
            !unverified.contains(&tool.app)
                && !needs_review.contains(&tool.app)
                && (browse || matched_tools[&tool.app].contains(&tool.tool))
        });
        let collision = results.iter().any(|item| {
            item.get("request").is_some() && installed.iter().any(|id| item["id"] == *id)
        });
        let multiple = results
            .iter()
            .any(|entry| entry.get("installations").is_some());
        let next = if search.is_category() {
            "A category identifies services only. Use runtap_search with a service name to inspect its tools."
        } else if multiple {
            "Choose one ID from installations. Use runtap_request with action access and that app ID."
        } else if collision {
            "The installed app and catalog entry with the same ID are different. For the catalog entry, use runtap_request with its request fields and the tools you need."
        } else if browse {
            "Catalog entries can be installed. Only granted tools can run now. Search by task or app.tool. For existing automations use runtap_read topic schedules, for a new app use topic starter."
        } else if dotted.is_some() && qualified.is_none() && !ids.is_empty() {
            "No exact app ID matched. These are keyword suggestions only. Verify the app ID before requesting access."
        } else if ids.is_empty() && qualified.is_some() && after.is_empty() {
            "No matching tool. Use runtap_read with topic app and the app ID, omitting tool to list available names."
        } else if ids.is_empty() {
            "Try fewer words or omit query to browse. For custom apps use runtap_read topic starter."
        } else if installed.is_empty()
            && results
                .iter()
                .any(|entry| entry.get("without_account").is_some())
        {
            "Prefer a matching read in without_account. Before calling it, use runtap_request action access with all needed app.tool names together."
        } else if installed.is_empty() {
            "Inspect with runtap_read topic app or request needed app.tool names together with runtap_request action access."
        } else if matched_tools.values().all(Vec::is_empty) {
            "No installed tools matched. Try a different task or check whether the app has been deployed."
        } else {
            "Inspect a match with runtap_read topic app and tool. Use runtap_request access only for missing grants."
        };
        let mut response = json!({
            "integrations":results,"next_after":next_after,"needs_review":needs_review,
            "catalog_unavailable":unavailable,"installed":installed,"granted":granted,"next":next
        });
        if !browse {
            response["matches"] = json!(matched_tools);
            if !collision
                && !multiple
                && next_after.is_none()
                && let [app] = installed.as_slice()
                && let Some((version, manifest)) = preview
                && (dotted.is_none() || qualified.is_some())
            {
                let granted = granted
                    .iter()
                    .map(|tool| tool.tool.as_str())
                    .collect::<Vec<_>>();
                inline_tools(&mut response, app, &manifest, &matched_tools[app], &granted);
                if response.get("tool").is_some() {
                    workspace
                        .annotate_tool(actor, app, Some(&version), &manifest, &mut response)
                        .map_err(|e| ErrorData::internal_error(e.1, None))?;
                }
            }
        }
        if ids.is_empty()
            && after.is_empty()
            && let Some((id, title)) =
                search.suggestion(listings().map(|entry| (entry.id.as_str(), entry.title.as_str())))
        {
            response["suggestion"] = json!({"id":id, "title":title});
            response["next"] = json!(
                "No action matched. Use runtap_search with suggestion.id as the query to see available tools."
            );
        }
        if !unverified.is_empty() {
            response["unverified"] = json!(unverified);
            response["next"] = json!("Retry search for unverified apps before requesting access.");
        }
        if !unreadable.is_empty() {
            response["warning"] =
                json!("Some installed apps could not be inspected. Retry if a tool is missing.");
        }
        Ok(response)
    }
}

fn fits(value: &impl serde::Serialize) -> bool {
    serde_json::to_writer(&mut [0u8; INLINE_TOOL_BYTES][..], value).is_ok()
}

fn inline_tools(
    response: &mut Value,
    app: &str,
    manifest: &Value,
    matches: &[impl AsRef<str>],
    granted: &[&str],
) {
    if let [name] = matches {
        let name = name.as_ref();
        if let Some(tool) = crate::apps::manifest::tool(manifest, name)
            && fits(tool.definition)
        {
            response["tool"] = tool.definition.clone();
            response["next"] = if granted.is_empty() {
                json!(format!(
                    "Use {REQUEST} with action access, app {app} and tools [\"{name}\"]."
                ))
            } else {
                json!(format!(
                    "Use {CALL} with tool {app}.{name} and input matching tool.input."
                ))
            };
        }
    } else if (1..=4).contains(&granted.len()) {
        let definitions: Vec<_> = crate::apps::manifest::tools(manifest)
            .filter(|tool| granted.contains(&tool.name))
            .map(|tool| tool.definition)
            .collect();
        if fits(&definitions) {
            response["granted_tools"] = json!(definitions);
            response["next"] = json!(format!(
                "Use granted_tools directly. Call {CALL} with tool {app}.<name> and input matching its schema."
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_request_parses_single_and_batch_and_rejects_mixed() {
        let single: CallRequest =
            serde_json::from_value(json!({"tool": "mail.list", "input": {"limit": 5}})).unwrap();
        assert!(matches!(single, CallRequest::Single(c) if c.tool == "mail.list"));

        let batch: CallRequest = serde_json::from_value(json!({
            "calls": [
                {"tool": "mail.list", "input": {}},
                {"tool": "mail.get", "input": {"id": "1"}, "account": "acct-1"}
            ]
        }))
        .unwrap();
        match batch {
            CallRequest::Batch(b) => {
                assert_eq!(b.calls.len(), 2);
                assert_eq!(b.calls[0].tool, "mail.list");
                assert_eq!(b.calls[1].account.as_deref(), Some("acct-1"));
            }
            _ => panic!("expected batch"),
        }

        // Mixed tool + calls must be rejected
        assert!(
            serde_json::from_value::<CallRequest>(json!({
                "tool": "mail.list",
                "calls": [{"tool": "mail.get"}]
            }))
            .is_err()
        );
    }
}
