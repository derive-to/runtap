use std::sync::Arc;

use rmcp::{
    ErrorData,
    model::{JsonObject, Tool, ToolAnnotations},
};
use serde_json::{Value, json};

use super::{Mcp, outside_grant};
use crate::{access::AuthorizedAgent, catalog};

pub(super) const SEARCH: &str = "runtap_search";

pub(super) fn search_tool() -> Tool {
    let schema = json!({
        "type":"object", "additionalProperties":false,
        "properties":{"query":{"type":"string","maxLength":160,"description":"Service, task or tool. Omit for a catalog overview."}}
    });
    Tool::new(SEARCH, "Discover integrations you can request, including on an empty workspace. Search by service or tool.", Arc::new(schema.as_object().unwrap().clone()))
        .annotate(ToolAnnotations::new().read_only(true))
}

impl Mcp {
    pub(super) async fn search_workspace(
        &self,
        actor: &AuthorizedAgent,
        args: JsonObject,
    ) -> Result<Value, ErrorData> {
        if !self
            .accounts
            .workspace_allowed(actor)
            .map_err(|_| outside_grant())?
        {
            return Err(outside_grant());
        }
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
            let Ok(index) =
                catalog::web::catalog(&self.dispatch.public_http, feed.as_deref()).await
            else {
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
        Ok(json!({"integrations":results,"catalog_unavailable":unavailable}))
    }
}
