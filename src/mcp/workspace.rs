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
use crate::{access::AuthorizedAgent, catalog};

pub(super) const REQUEST: &str = "runtap_request";
pub(super) const STATUS: &str = "runtap_status";
pub(super) const QUERY: &str = "runtap_query";
pub(super) const CALL: &str = "runtap_call";
pub(super) const READ: &str = "runtap_read";
pub(super) const SEARCH: &str = "runtap_search";

pub(super) fn definitions() -> Vec<Tool> {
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
            "Inspect an app or tool schema, read SDK examples, get a starter for building a persistent dashboard with storage, check source without publishing, or read approved source and schedules.",
            json!({
                "topic":{"type":"string","enum":["app","starter","sdk","check","source","schedules"]},
                "origin":{"type":"string","description":"For configurable catalog entries, supply a service origin matching configuration."},
                "section":{"type":"string","description":"Optional SDK section title. Omit to list."},
                "app":{"type":"string"},"tool":{"type":"string","description":"Optional bare name for topic app."},
                "files":{"type":"object","additionalProperties":{"type":"string"},"description":"Complete text files for check."},
                "tests":{"type":"array","maxItems":8,"items":{"type":"object","required":["tool","input"],"properties":{"tool":{"type":"string"},"input":{}}},"description":"For check, run local tools in order against one disposable database. No accounts or network."}
            }),
            vec!["topic"],
            true,
        ),
        describe(
            REQUEST,
            "Request human review to install a catalog integration or access specific tools, deploy a custom app, or start and control persistent workflows. Share approval_url. Never ask for secrets.",
            json!({
                "action":{"type":"string","enum":["install","access","deploy","workflow","control"]},
                "app":{"type":"string","description":"App ID. For install, use catalog ID unless installing a second copy."},
                "tools":{"type":"array","items":{"type":"string"},"description":"Bare names for interactive calls. Omit for workflow-only installs."},
                "edit":{"type":"boolean","description":"Access only. Request maintenance rights for source and shared schedules."},
                "files":{"type":"object","additionalProperties":{"type":"string"},"description":"Deploy a complete app.ts and optional page.html. Use runtap_read starter and check first. Include tools you need approved."},
                "base":{"type":"string","description":"Update only. Current source revision from runtap_read source."},
                "schedule":{"type":"string","description":"Schedule ID for control."},
                "command":{"type":"string","enum":["run","pause","resume","cancel"]},
                "plan":{"type":"object","description":"Workflow only. Omit tools. {run_as:'personal',cron:{expression:'0 9 * * MON',timezone:'UTC'},steps:[{app_id,tool,input},{app_id,tool,input,from_previous:{field:'/resultKey'}}]}. Use due_at (Unix ms) instead of cron for once. App must participate. The user approves this plan separately from interactive access."},
                "entry":{"type":"string","description":"Catalog ID when different from app ID."},
                "origin":{"type":"string","description":"Only for a configurable service destination."}
            }),
            vec!["action", "app"],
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
            QUERY,
            "Read from an approved read-only app.tool. Prefer this for lookups. Writes require runtap_call.",
            json!({"tool":{"type":"string"},"input":{"type":"object"}}),
            vec!["tool"],
            true,
        ),
        describe(
            CALL,
            "Run a write with a JSON object. For lookups use runtap_query. Approvals and connections may need the user.",
            json!({"tool":{"type":"string"},"input":{"type":"object"}}),
            vec!["tool"],
            false,
        ),
    ]
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Call {
    pub tool: String,
    #[serde(default)]
    pub input: JsonObject,
}

const MAX_QUERY: usize = 64 + 1 + 128;

fn search_tool() -> Tool {
    let schema = json!({
        "type":"object", "additionalProperties":false,
        "properties":{"query":{"type":"string","maxLength":MAX_QUERY,"description":"Service, task or tool. Omit for a catalog overview."},"after":{"type":"string","maxLength":160,"description":"Continue from next_after with the same query."}}
    });
    Tool::new(SEARCH, "Find services and tools by task or app.tool, including installed apps. Check granted before requesting access.", Arc::new(schema.as_object().unwrap().clone()))
        .annotate(ToolAnnotations::new().read_only(true))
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
        let read = serde_json::from_value(Value::Object(args)).map_err(|_| {
            ErrorData::invalid_params("Provide a topic and only its relevant arguments.", None)
        })?;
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
        let proposal = serde_json::from_value(Value::Object(args)).map_err(|_| {
            ErrorData::invalid_params("Provide action, app and specific tools.", None)
        })?;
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
            .status(actor, id)
            .map_err(|e| ErrorData::invalid_params(e.1, None))
    }

    pub(super) async fn search_workspace(
        &self,
        actor: &AuthorizedAgent,
        args: JsonObject,
    ) -> Result<Value, ErrorData> {
        let host = &self.workspace(actor)?.host;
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
            .app_access(actor.principal(), None)
            .map_err(|_| outside_grant())?;
        let dotted = query.trim().split_once('.');
        let qualified = dotted.filter(|(app, tool)| {
            !tool.is_empty()
                && !tool.contains(char::is_whitespace)
                && (accessible.iter().any(|entry| entry.id == *app)
                    || catalogs
                        .iter()
                        .any(|index| index.entries().iter().any(|entry| entry.id == *app)))
        });
        let include = |id: &str| id > after.as_str() && qualified.is_none_or(|(app, _)| id == app);
        let query = query.to_lowercase().replace(['_', '-', '.'], " ");
        let browse = query.trim().is_empty();
        let matches = |keywords: &str| {
            let text = keywords.to_lowercase().replace(['_', '-', '.'], " ");
            query.split_whitespace().all(|word| text.contains(word))
        };
        let mut results = Vec::new();
        for index in catalogs {
            for entry in index.entries() {
                if !include(&entry.id) {
                    continue;
                }
                let name = format!("{} {}", entry.id, entry.title);
                if !matches(&format!(
                    "{name} {} {}",
                    entry.description,
                    entry.capabilities.join(" ")
                )) {
                    continue;
                }
                let mut result = json!({"id":entry.id,"title":entry.title});
                if !browse {
                    let tools = entry
                        .capabilities
                        .iter()
                        .filter(|tool| {
                            qualified.map_or_else(
                                || matches(&format!("{name} {tool}")),
                                |(_, key)| tool.as_str() == key,
                            )
                        })
                        .collect::<Vec<_>>();
                    if qualified.is_some() && tools.is_empty() && !entry.capabilities.is_empty() {
                        continue;
                    }
                    result["description"] = json!(entry.description);
                    result["tools"] = if tools.is_empty() {
                        json!(entry.capabilities)
                    } else {
                        json!(tools)
                    };
                    if let Some(configuration) = &entry.configuration {
                        result["configuration"] = json!(configuration);
                    }
                }
                results.push(result);
            }
        }
        let mut ids = results
            .iter()
            .filter_map(|row| row["id"].as_str())
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let mut installed = Vec::new();
        let mut matched_tools = BTreeMap::new();
        for app in accessible {
            if !include(&app.id) {
                continue;
            }
            if !browse {
                let name = format!("{} {}", app.id, app.name.as_deref().unwrap_or_default());
                let active = host.apps.active_manifest::<Value>(&app.id).ok().flatten();
                let mut tools = Vec::new();
                if let Some((_, manifest)) = active {
                    for tool in crate::apps::manifest::tools(&manifest) {
                        let description =
                            tool.definition["description"].as_str().unwrap_or_default();
                        if qualified.map_or_else(
                            || matches(&format!("{name} {} {description}", tool.name)),
                            |(_, key)| tool.name == key,
                        ) {
                            tools.push(tool.name.to_owned());
                        }
                    }
                }
                if tools.is_empty() && !ids.contains(&app.id) && !matches(&name) {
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
        granted.retain(|tool| installed.binary_search(&tool.app).is_ok());
        for app in granted.iter().map(|t| &t.app).collect::<BTreeSet<_>>() {
            let active = host.apps.active_digest(app).ok().flatten();
            if !active.is_some_and(|version| {
                self.accounts
                    .check_workspace_version(actor, app, &version)
                    .is_ok()
            }) {
                needs_review.insert(app.clone());
            }
        }
        granted.retain(|tool| !needs_review.contains(&tool.app));
        let next = if browse {
            "Use runtap_read topic app to inspect tools, starter for custom apps with dashboards and storage. Use runtap_request for installation, access, deployment or scheduled workflows. Prefer runtap_query for reads and runtap_call for writes."
        } else if dotted.is_some() && qualified.is_none() && !ids.is_empty() {
            "No exact app ID matched. These are keyword suggestions only. Verify the app ID before requesting access."
        } else if ids.is_empty() {
            "Try fewer words or omit query to browse. For custom apps use runtap_read topic starter."
        } else if installed.is_empty() {
            "Inspect with runtap_read topic app. Use runtap_request action install with app and tools (bare names)."
        } else {
            "Use matches for installed tools. Granted reads use runtap_query, writes runtap_call. Otherwise runtap_request access if installed, install if absent."
        };
        let mut response = json!({
            "integrations":results,"next_after":next_after,"needs_review":needs_review,
            "catalog_unavailable":unavailable,"installed":installed,"granted":granted,"next":next
        });
        if !browse {
            response["matches"] = json!(matched_tools);
        }
        Ok(response)
    }
}
