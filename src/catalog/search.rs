use serde_json::Value;

pub struct Query<'a> {
    text: &'a str,
    phrase: String,
    pub(crate) qualified: Option<(&'a str, &'a str)>,
    pub(crate) unknown_app: bool,
}

fn words(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn contains(field: &str, term: &str) -> bool {
    field.contains(term)
        || field
            .split_whitespace()
            .flat_map(str::chars)
            .eq(term.chars())
}

impl<'a> Query<'a> {
    pub fn new<'b>(text: &'a str, mut ids: impl Iterator<Item = &'b str>) -> Self {
        let text = text.trim();
        let text = text
            .split_once(' ')
            .filter(|(verb, rest)| {
                verb.eq_ignore_ascii_case("find") && rest.contains(char::is_alphanumeric)
            })
            .map_or(text, |(_, rest)| rest.trim_start());
        let dotted = text
            .split_once('.')
            .filter(|(_, key)| !key.is_empty() && !key.contains(char::is_whitespace));
        let qualified = dotted.filter(|(app, _)| ids.any(|id| id.eq_ignore_ascii_case(app)));
        Self {
            text,
            phrase: words(text),
            qualified,
            unknown_app: dotted.is_some() && qualified.is_none(),
        }
    }

    pub(crate) fn browse(&self) -> bool {
        self.text.is_empty()
    }

    fn terms(&self) -> impl Iterator<Item = &str> {
        self.phrase
            .split_whitespace()
            .map(|term| if term == "email" { "mail" } else { term })
    }

    pub(crate) fn matches(&self, text: &str) -> bool {
        let field = words(text);
        self.browse()
            || (!self.phrase.is_empty() && self.terms().all(|term| contains(&field, term)))
    }

    pub fn entry<'b>(
        &self,
        id: &str,
        title: &str,
        description: &str,
        tools: impl Iterator<Item = &'b str>,
        without_account: impl Iterator<Item = &'b str>,
    ) -> Option<(u8, Vec<&'b str>)> {
        if self.browse() {
            return Some((0, Vec::new()));
        }
        if let Some((app, key)) = self.qualified {
            if !id.eq_ignore_ascii_case(app) {
                return None;
            }
            return exact_tool(key, tools).map(|name| (0, vec![name]));
        }
        if self.phrase.is_empty() {
            return None;
        }
        let id = words(id);
        let title = words(title);
        let description = words(description);
        let labels: Vec<_> = tools.map(|name| (name, words(name))).collect();
        if self.text.contains('_')
            && let Some(name) = exact_tool(self.text, labels.iter().map(|(name, _)| *name))
        {
            return Some((1, vec![name]));
        }
        let task: Vec<_> = self
            .terms()
            .filter(|term| !contains(&id, term) && !contains(&title, term))
            .collect();
        let mut required = Vec::new();
        for term in &task {
            if labels.iter().any(|(_, label)| contains(label, term)) {
                required.push(*term);
            } else if !description.contains(term) {
                return None;
            }
        }
        let mut matches: Vec<_> = labels
            .iter()
            .filter(|(_, label)| required.iter().all(|term| contains(label, term)))
            .collect();
        if matches.is_empty() && !required.is_empty() {
            if !description.contains(&task.join(" ")) {
                return None;
            }
            matches.extend(
                labels
                    .iter()
                    .filter(|(_, label)| contains(label, required[0])),
            );
        }
        let rank = if id == self.phrase || title == self.phrase {
            0
        } else if id.starts_with(&self.phrase)
            || title.starts_with(&self.phrase)
            || matches.iter().any(|(_, label)| *label == self.phrase)
        {
            2
        } else if description.contains(&self.phrase)
            || matches
                .iter()
                .any(|(_, label)| label.contains(&self.phrase))
        {
            3
        } else {
            4
        };
        let mut public: Vec<_> = without_account.collect();
        if !public.is_empty()
            && !required.is_empty()
            && task.len() > required.len() + 1
            && description.contains(&task.join(" "))
        {
            public.retain(|name| {
                let label = words(name);
                required
                    .iter()
                    .filter(|term| !contains(&label, term))
                    .count()
                    <= 1
            });
            return Some((rank, public));
        }
        Some((rank, matches.into_iter().map(|(name, _)| *name).collect()))
    }

    pub fn ranked(&self, mut hits: Vec<(u8, Value)>) -> Vec<Value> {
        if !self.browse() {
            if hits.iter().any(|(rank, _)| *rank == 1) {
                hits.retain(|(rank, _)| *rank <= 1);
            }
            hits.sort_by(|(rank, a), (other, b)| {
                rank.cmp(other)
                    .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
            });
        }
        hits.into_iter().map(|(_, hit)| hit).collect()
    }
}

pub(crate) fn exact_tool<'a>(key: &str, names: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let matches: Vec<_> = names
        .filter(|name| name.eq_ignore_ascii_case(key))
        .collect();
    match matches.as_slice() {
        [one] => Some(*one),
        _ => matches.into_iter().find(|name| *name == key),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_tool_names_do_not_leak_similar_capabilities() {
        let find = Query::new("get_user", ["alpha", "beta"].into_iter());
        let mut hits = Vec::new();
        for (app, tools) in [
            ("alpha", ["get-user", "get_user", "get_user_stats"]),
            ("beta", ["get.user", "get-user", "get_user_stats"]),
        ] {
            let (rank, names) = find
                .entry(app, app, "", tools.into_iter(), std::iter::empty())
                .unwrap();
            hits.push((rank, serde_json::json!({"id":app,"tools":names})));
        }
        let expected = serde_json::json!({"id":"alpha","tools":["get_user"]});
        assert_eq!(find.ranked(hits), vec![expected]);
    }

    #[test]
    fn exact_spelling_breaks_case_ties() {
        let tools = ["fetchItem", "fetchitem", "add_item"];
        for (text, expected) in [
            ("APP.fetchItem", Some("fetchItem")),
            ("app.FETCHITEM", None),
            ("app.ADD_ITEM", Some("add_item")),
            ("app.add-item", None),
            ("app.item", None),
        ] {
            let query = Query::new(text, ["app"].into_iter());
            let hit = query.entry(
                "app",
                "App",
                "Fetch items",
                tools.into_iter(),
                std::iter::empty(),
            );
            assert_eq!(hit.map(|(_, names)| names[0]), expected, "{text}");
        }
    }
}
