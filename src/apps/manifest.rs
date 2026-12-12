use serde_json::Value;

pub(crate) struct Tool<'a> {
    pub(crate) name: &'a str,
    pub(crate) definition: &'a Value,
}

impl Tool<'_> {
    pub(crate) fn read_only(&self) -> bool {
        self.definition["readOnly"].as_bool() == Some(true)
    }
}

pub(crate) fn tools(manifest: &Value) -> impl Iterator<Item = Tool<'_>> {
    manifest["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|definition| {
            Some(Tool {
                name: definition["name"].as_str()?,
                definition,
            })
        })
}

pub(crate) fn tool<'a>(manifest: &'a Value, name: &str) -> Option<Tool<'a>> {
    tools(manifest).find(|tool| tool.name == name)
}
