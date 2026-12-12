use std::collections::BTreeSet;

use rmcp::model::Prompt;
use serde::Deserialize;
use serde_json::Value;

use crate::access::ToolAccess;

pub struct PublishedSkill {
    pub prompt: Prompt,
    pub instructions: String,
    required: Vec<ToolAccess>,
}

impl PublishedSkill {
    pub(super) fn is_allowed(&self, grants: &[ToolAccess]) -> bool {
        !self.required.is_empty() && self.required.iter().all(|tool| grants.contains(tool))
    }
}

#[derive(Deserialize)]
struct SkillDefinition {
    description: Option<String>,
    instructions: String,
    #[serde(default)]
    tools: Vec<String>,
}

pub(super) fn published(
    app: &str,
    manifest: &Value,
    granted: &BTreeSet<&str>,
) -> Vec<PublishedSkill> {
    let Some(tools) = manifest.get("tools").and_then(Value::as_array) else {
        return Vec::new();
    };
    let current: BTreeSet<_> = tools
        .iter()
        .filter(|tool| tool.get("input").is_some_and(Value::is_object))
        .filter_map(|tool| tool.get("name")?.as_str())
        .filter(|tool| granted.contains(tool))
        .collect();
    let Some(anchor) = current.first() else {
        return Vec::new();
    };
    let Some(skills) = manifest.get("skills").and_then(Value::as_object) else {
        return Vec::new();
    };
    skills
        .iter()
        .filter_map(|(name, definition)| {
            if name.is_empty()
                || app.len() + 1 + name.len() > 128
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            {
                return None;
            }
            let skill = SkillDefinition::deserialize(definition).ok()?;
            if skill.instructions.trim().is_empty()
                || skill.instructions.len() > 64 * 1024
                || skill
                    .tools
                    .iter()
                    .any(|tool| !current.contains(tool.as_str()))
            {
                return None;
            }
            let tools = if skill.tools.is_empty() {
                vec![(*anchor).to_owned()]
            } else {
                skill.tools
            };
            Some(PublishedSkill {
                prompt: Prompt::new(format!("{app}.{name}"), skill.description, None),
                instructions: skill.instructions,
                required: tools
                    .into_iter()
                    .map(|tool| ToolAccess {
                        app: app.to_owned(),
                        tool,
                    })
                    .collect(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requires_a_current_app_scope_and_every_referenced_tool() {
        let manifest = json!({
            "tools": [{"name": "read", "input": {}}, {"name": "write", "input": {}}],
            "skills": {
                "read": {"instructions": "Read notes", "tools": ["read"]},
                "edit": {"instructions": "Change notes", "tools": ["read", "write"]},
                "guide": {"instructions": "Orient yourself"},
                "removed": {"instructions": "Removed tool", "tools": ["old"]}
            }
        });
        assert!(published("notes", &manifest, &BTreeSet::from(["old"])).is_empty());
        let scopes = BTreeSet::from(["read", "old"]);
        let skills = published("notes", &manifest, &scopes);
        assert_eq!(
            skills
                .iter()
                .map(|skill| skill.prompt.name.as_str())
                .collect::<Vec<_>>(),
            ["notes.guide", "notes.read"]
        );
        let mut scopes = scopes;
        scopes.insert("write");
        let skills = published("notes", &manifest, &scopes);
        let edit = &skills[0];
        assert_eq!(edit.prompt.name, "notes.edit");
        let read = ToolAccess {
            app: "notes".to_owned(),
            tool: "read".to_owned(),
        };
        assert!(!edit.is_allowed(std::slice::from_ref(&read)));
        assert!(edit.is_allowed(&[
            read,
            ToolAccess {
                app: "notes".to_owned(),
                tool: "write".to_owned()
            }
        ]));
    }
}
