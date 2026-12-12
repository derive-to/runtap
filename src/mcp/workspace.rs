mod author;
mod read;
mod review;
pub(crate) use review::Workspace;
pub(super) use review::routes;

use std::sync::Arc;

use rmcp::{
    ErrorData,
    model::{JsonObject, Tool, ToolAnnotations},
};
use serde_json::{Value, json};

use super::{Mcp, outside_grant};
use crate::{access::AuthorizedAgent, catalog};

pub(super) const REQUEST: &str = "runtap_request";
pub(super) const STATUS: &str = "runtap_status";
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
            "Inspect an app or tool schema, get a starter for building a persistent dashboard with storage, check source without publishing, or read approved source and schedules.",
            json!({
                "topic":{"type":"string","enum":["app","starter","check","source","schedules"]},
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
                "tools":{"type":"array","items":{"type":"string"},"description":"Only necessary tool names, without app prefix."},
                "edit":{"type":"boolean","description":"Access only. Request maintenance rights for source and schedules."},
                "files":{"type":"object","additionalProperties":{"type":"string"},"description":"Deploy a complete app.ts and optional page.html. Use runtap_read starter and check first. Include tools you need approved."},
                "base":{"type":"string","description":"Update only. Current source revision from runtap_read source."},
                "schedule":{"type":"string","description":"Schedule ID for control."},
                "command":{"type":"string","enum":["run","pause","resume","cancel"]},
                "plan":{"type":"object","description":"Workflow only. Omit tools. {run_as:'personal',cron:{expression:'0 9 * * MON',timezone:'UTC'},steps:[{app_id,tool,input},{app_id,tool,input,from_previous:{field:'/resultKey'}}]}. Use due_at (Unix ms) instead of cron for once. App must participate. All step tools must already be granted."},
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
            CALL,
            "Call an approved app.tool with a JSON object. Tool approvals and account connections may require user action.",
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

fn search_tool() -> Tool {
    let schema = json!({
        "type":"object", "additionalProperties":false,
        "properties":{"query":{"type":"string","maxLength":160,"description":"Service, task or tool. Omit for a catalog overview."}}
    });
    Tool::new(SEARCH, "Discover integrations you can request, including on an empty workspace. Search by service or tool.", Arc::new(schema.as_object().unwrap().clone()))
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
        let query = match args.get("query") {
            None if args.is_empty() => String::new(),
            Some(Value::String(q)) if q.len() <= 160 && args.len() == 1 => q.to_lowercase(),
            _ => {
                return Err(ErrorData::invalid_params(
                    "Provide a short search query.",
                    None,
                ));
            }
        };
        let mut results = Vec::new();
        let mut unavailable = false;
        for feed in std::iter::once(None).chain(catalog::suggested().map(Some)) {
            let Ok(index) = catalog::web::catalog(&host.public_http, feed.as_deref()).await else {
                unavailable = true;
                continue;
            };
            for entry in index.entries() {
                let keywords = format!(
                    "{} {} {} {}",
                    entry.id,
                    entry.title,
                    entry.description,
                    entry.capabilities.join(" ")
                )
                .to_lowercase()
                .replace('_', " ");
                if !query
                    .replace('_', " ")
                    .split_whitespace()
                    .all(|word| keywords.contains(word))
                {
                    continue;
                }
                let mut result = json!({"id":entry.id,"title":entry.title});
                if !query.trim().is_empty() {
                    result["description"] = json!(entry.description);
                    result["tools"] = json!(entry.capabilities);
                }
                results.push(result);
            }
        }
        let installed = self
            .accounts
            .app_access(actor.principal(), None)
            .map_err(|_| outside_grant())?
            .into_iter()
            .map(|app| app.id)
            .collect::<Vec<_>>();
        let granted = self
            .accounts
            .agent_scope(actor)
            .map_err(|_| outside_grant())?
            .0;
        Ok(
            json!({"integrations":results,"catalog_unavailable":unavailable,"installed":installed,"granted":granted,
            "next":"Use runtap_read topic app to inspect tools, starter for custom apps with dashboards and storage. Use runtap_request for installation, access, deployment or scheduled workflows. Call approved tools with runtap_call."}),
        )
    }
}
