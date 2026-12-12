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
            "Inspect a tool schema (topic app), get a dashboard starter or SDK examples, test files, or read approved source and schedules.",
            json!({
                "topic":{"type":"string","enum":["app","starter","sdk","check","source","schedules"]},
                "origin":{"type":"string","description":"For app with configuration, supply the service origin."},
                "section":{"type":"string","description":"SDK title. Omit to list."},
                "app":{"type":"string"},"tool":{"type":"string","description":"For app. Omit to list tools."},
                "files":{"type":"object","additionalProperties":{"type":"string"},"description":"Complete text files for check."},
                "tests":{"type":"array","maxItems":8,"items":{"type":"object","required":["tool","input"],"properties":{"tool":{"type":"string"},"input":{}}},"description":"Check in order on one disposable database. No accounts or network."}
            }),
            vec!["topic"],
            true,
        ),
        describe(
            REQUEST,
            "Request installation, access, deployment or workflow changes. Share approval_url and wait for the user.",
            json!({
                "action":{"type":"string","enum":["install","access","deploy","workflow","control"]},
                "app":{"type":"string","description":"App ID, usually the catalog ID."},
                "tools":{"type":"array","items":{"type":"string"},"description":"Bare names for interactive access only."},
                "edit":{"type":"boolean","description":"Access only. Maintain source and shared schedules."},
                "files":{"type":"object","additionalProperties":{"type":"string"},"description":"Deploy app.ts and optional page.html after runtap_read starter and check."},
                "base":{"type":"string","description":"Update with base from runtap_read source."},
                "schedule":{"type":"string","description":"Schedule ID for control."},
                "command":{"type":"string","enum":["run","pause","resume","cancel"]},
                "plan":{"type":"object","description":"Workflow only, omit tools. {run_as:'personal',cron:{expression:'0 9 * * MON',timezone:'UTC'},steps:[{app_id,tool,input},{app_id,tool,input,from_previous:{field:'/resultKey'}}]}. For one run replace cron with due_at (Unix ms). Include app in steps. Separate approval from interactive access."},
                "entry":{"type":"string","description":"Catalog ID when different from app ID."},
                "origin":{"type":"string","description":"Configurable service origin."}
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
            "Look up data with a granted read-only app.tool.",
            json!({"tool":{"type":"string"},"input":{"type":"object"}}),
            vec!["tool"],
            true,
        ),
        describe(
            CALL,
            "Run a granted app.tool write. For reads use runtap_query.",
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
        "properties":{"query":{"type":"string","maxLength":MAX_QUERY,"description":"Service, keywords or app.tool. Omit to browse."},"after":{"type":"string","maxLength":160,"description":"Continue from next_after with the same query."}}
    });
    Tool::new(
        SEARCH,
        "Find connected services, saved data sources and available integrations. Check granted before requesting access.",
        Arc::new(schema.as_object().unwrap().clone()),
    )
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
        let hint = match args.get("topic").and_then(Value::as_str) {
            Some("app") => "Provide app, optionally tool and origin.",
            Some("check") => {
                "Provide files as a path-to-text object and optional tests with tool and input."
            }
            Some("source" | "schedules") => "Provide only topic and app.",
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
        let hint = match args.get("action").and_then(Value::as_str) {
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
        let normalize = |text: &str| text.to_lowercase().replace(['_', '-', '.'], " ");
        let keywords = normalize(query.trim());
        let words = keywords.split_whitespace().collect::<Vec<_>>();
        let browse = words.is_empty();
        let find = query.trim().to_lowercase().starts_with("find ") && words.len() > 1;
        let required = if find { &words[1..] } else { &words[..] };
        let matches = |keywords: &str| {
            let text = normalize(keywords);
            required.iter().all(|word| text.contains(*word))
        };
        let has_term =
            |text: &str, term: &str| text.split_whitespace().any(|token| token.starts_with(term));
        let mut results = Vec::new();
        for index in catalogs {
            for entry in index.entries() {
                if !include(&entry.id) {
                    continue;
                }
                let name = format!("{} {}", entry.id, entry.title);
                let capabilities = normalize(&entry.capabilities.join(" "));
                if !matches(&format!("{name} {} {capabilities}", entry.description)) {
                    continue;
                }
                let mut result = json!({"id":entry.id,"title":entry.title});
                if !browse {
                    let name = normalize(&name);
                    let terms = words
                        .iter()
                        .copied()
                        .filter(|word| !name.contains(*word) && has_term(&capabilities, word))
                        .collect::<Vec<_>>();
                    let tools = entry
                        .capabilities
                        .iter()
                        .filter(|tool| {
                            if let Some((_, key)) = qualified {
                                return tool.as_str() == key;
                            }
                            let tool = normalize(tool);
                            terms.iter().all(|term| has_term(&tool, term))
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
                let named_find = |tool: &String| has_term(&normalize(tool), "find");
                if find && tools.iter().any(named_find) {
                    tools.retain(named_find);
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
            "Search by task or app.tool. Inspect with runtap_read topic app, or use topic starter to build a dashboard with storage."
        } else if dotted.is_some() && qualified.is_none() && !ids.is_empty() {
            "No exact app ID matched. These are keyword suggestions only. Verify the app ID before requesting access."
        } else if ids.is_empty() {
            "Try fewer words or omit query to browse. For custom apps use runtap_read topic starter."
        } else if installed.is_empty() {
            "Inspect via runtap_read topic app, then runtap_request install with app and bare tool names."
        } else {
            "Use matches for installed tools. If not granted, runtap_request access if installed or install if absent."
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
