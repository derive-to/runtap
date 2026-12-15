use serde_json::Value;
use std::collections::HashSet;

pub struct Query<'a> {
    text: &'a str,
    phrase: String,
    pub(crate) category_ids: HashSet<String>,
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

fn mentions(phrase: &str, name: &str) -> bool {
    !name.is_empty() && format!(" {phrase} ").contains(&format!(" {name} "))
}

fn starts_word(field: &str, term: &str) -> bool {
    field.split_whitespace().any(|word| word.starts_with(term))
}

fn filler(term: &str) -> bool {
    matches!(term, "a" | "an" | "the" | "to")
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
            category_ids: HashSet::new(),
            qualified,
            unknown_app: dotted.is_some() && qualified.is_none(),
        }
    }

    pub fn catalog<'b>(
        text: &'a str,
        entries: impl Iterator<Item = (&'b str, &'b str, Option<&'b str>)> + Clone,
    ) -> Self {
        let mut query = Self::new(text, entries.clone().map(|(id, _, _)| id));
        if query.phrase.is_empty() || query.identifier() {
            return query;
        }
        let mut ids = HashSet::new();
        for (id, title, category) in entries {
            if words(id) == query.phrase || words(title) == query.phrase {
                return query;
            }
            if category.is_some_and(|label| words(label) == query.phrase) {
                ids.insert(id.to_owned());
            }
        }
        query.category_ids = ids;
        query
    }

    pub fn is_category(&self) -> bool {
        !self.category_ids.is_empty()
    }

    fn identifier(&self) -> bool {
        self.qualified.is_some()
            || self.text.contains('_')
            || self
                .text
                .split_whitespace()
                .any(|word| word.trim_end_matches('.').contains('.'))
    }

    pub(crate) fn browse(&self) -> bool {
        self.text.is_empty()
    }

    fn terms(&self) -> impl Iterator<Item = &str> {
        self.phrase
            .split_whitespace()
            .map(|term| if term == "email" { "mail" } else { term })
    }

    fn task(&self, name: &str, description: &str) -> Vec<&str> {
        self.terms()
            .filter(|term| {
                !filler(term)
                    && !mentions(name, term)
                    && !(*term == "mail"
                        && (name.contains("mail") || mentions(description, "email")))
            })
            .collect()
    }

    pub(crate) fn matches(
        &self,
        name: &str,
        tool: &str,
        description: &str,
        read_only: bool,
    ) -> bool {
        if self.phrase.is_empty() {
            return self.browse();
        }
        let name = words(name);
        let label = words(tool);
        let description = words(description);
        let named = self.terms().any(|term| mentions(&name, term));
        let task = self.task(&name, "");
        let Some(&verb) = task.first() else {
            return self.terms().any(|term| contains(&name, term));
        };
        let in_label = |term: &str| {
            if named {
                starts_word(&label, term)
            } else {
                contains(&name, term) || contains(&label, term)
            }
        };
        if task.iter().all(|term| in_label(term)) {
            return true;
        }
        let action = label.split_whitespace().next() == Some(verb)
            || (verb == "send" && label.starts_with("post ") && description.starts_with("send "));
        if !read_only && !action {
            return false;
        }
        if !named && (action || !self.phrase.contains(' ')) {
            return task
                .iter()
                .all(|term| in_label(term) || starts_word(&description, term));
        }
        let mut opening = description
            .split_whitespace()
            .filter(|word| !filler(word) && !mentions(&name, word));
        task.iter()
            .all(|term| opening.next().is_some_and(|word| word.starts_with(term)))
    }

    pub fn entry<'b>(
        &self,
        id: &str,
        title: &str,
        description: &str,
        tools: impl Iterator<Item = &'b str>,
        without_account: impl Iterator<Item = &'b str>,
    ) -> Option<(u8, Vec<&'b str>)> {
        if self.is_category() {
            return self.category_ids.contains(id).then(|| (2, Vec::new()));
        }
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
        let named = mentions(&self.phrase, &id) || mentions(&self.phrase, &title);
        let task = if named {
            self.task(&format!("{id} {title}"), &description)
        } else {
            self.terms()
                .filter(|term| !contains(&id, term) && !contains(&title, term))
                .collect()
        };
        let matches_term = if named { starts_word } else { contains };
        let mut required = Vec::new();
        for term in &task {
            if labels.iter().any(|(_, label)| matches_term(label, term)) {
                required.push(*term);
            } else if !description.contains(term) {
                return None;
            }
        }
        let mut matches: Vec<_> = labels
            .iter()
            .filter(|(_, label)| required.iter().all(|term| matches_term(label, term)))
            .collect();
        if matches.is_empty() && !required.is_empty() {
            if !description.contains(&task.join(" ")) {
                return None;
            }
            matches.extend(
                labels
                    .iter()
                    .filter(|(_, label)| matches_term(label, required[0])),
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
        if named
            && task.len() > required.len()
            && (required.len() < 2 || !description.contains(&task.join(" ")))
        {
            return None;
        }
        Some((rank, matches.into_iter().map(|(name, _)| *name).collect()))
    }

    pub fn suggestion<'b>(
        &self,
        entries: impl Iterator<Item = (&'b str, &'b str)>,
    ) -> Option<(&'b str, &'b str)> {
        if self.identifier() || !self.phrase.contains(' ') {
            return None;
        }
        let mut candidates = entries.filter(|(id, title)| {
            mentions(&self.phrase, &words(id)) || mentions(&self.phrase, &words(title))
        });
        let candidate = candidates.next()?;
        candidates.next().is_none().then_some(candidate)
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
    fn suggest_only_one_whole_service_name_in_an_ordinary_phrase() {
        let entries = [("chat", "Slack"), ("gcal", "Google Calendar"), ("app", "…")];
        let suggest = |text| {
            Query::new(text, entries.iter().map(|(id, _)| *id)).suggestion(entries.into_iter())
        };
        assert_eq!(suggest("Send a SLACK message."), Some(entries[0]));
        assert_eq!(suggest("Read chat, please"), Some(entries[0]));
        assert_eq!(suggest("open Google-Calendar!"), Some(entries[1]));
        for text in [
            "Slack",
            "Slackers chatty",
            "Slack and Google Calendar",
            "open this calendar",
            "chat.missing",
            "chat_task",
            "please use Slack.foo now",
            "contact nobody",
        ] {
            assert_eq!(suggest(text), None, "{text}");
        }
        let ambiguous = [("chat", "Slack"), ("slack", "Team")];
        assert_eq!(
            Query::new("send to Slack", std::iter::empty()).suggestion(ambiguous.into_iter()),
            None
        );
    }

    #[test]
    fn named_service_words_do_not_match_inside_other_words() {
        let matches = |query, service, tool, description| {
            Query::new(query, std::iter::empty()).matches(service, tool, description, false)
        };
        assert!(!matches(
            "update Airtable table",
            "Airtable",
            "update_record",
            "Change Airtable fields"
        ));
        assert!(!matches(
            "read Slack",
            "Slack",
            "post_message",
            "Send a thread reply"
        ));
        assert!(matches(
            "update Airtable record",
            "Airtable",
            "update_record",
            "Change Airtable fields"
        ));
        assert!(!matches(
            "create Airtable table",
            "Airtable",
            "create_records",
            "Create up to ten records in one table."
        ));
        assert!(matches(
            "update an Airtable record",
            "Airtable",
            "update_record",
            "Change Airtable fields"
        ));
        assert!(matches(
            "post the message to Slack",
            "Slack",
            "post_message",
            "Send a Slack message"
        ));
        assert!(matches(
            "send a Slack message",
            "Slack",
            "post_message",
            "Send a Slack message to a conversation."
        ));
        assert!(matches("send email", "Gmail", "send_draft", ""));
        assert!(matches("cord", "Ledger", "record", ""));
        for query in [
            "Gmail replace an email draft",
            "replace a draft",
            "replace Gmail draft",
        ] {
            assert!(!matches(
                query,
                "Gmail",
                "send_draft",
                "Replace a draft and send it in one Gmail request."
            ));
        }
    }

    #[test]
    fn exact_category_match_does_not_name_a_tool() {
        let entries = [
            ("alpha", "Alpha", Some("Team chat")),
            ("beta", "Beta", None),
        ];
        let find = |text, id| {
            Query::catalog(text, entries.into_iter()).entry(
                id,
                id,
                "Send mail",
                ["team_chat", "send_mail"].into_iter(),
                std::iter::empty(),
            )
        };
        assert_eq!(find("TEAM-chat!", "alpha"), Some((2, vec![])));
        assert_eq!(find("TEAM-chat!", "beta"), None);
        assert_eq!(find("team_chat", "alpha"), Some((1, vec!["team_chat"])));
        assert_eq!(
            find("Alpha.team_chat", "alpha"),
            Some((0, vec!["team_chat"]))
        );
        assert!(find("alpha.team-chat", "alpha").is_none());
        assert!(find("team chat mail", "alpha").is_none());
    }

    #[test]
    fn exact_services_override_category_labels() {
        let entries = [
            ("drive", "Drive", Some("Files")),
            ("files", "Email", None),
            ("box", "Box", Some("Email")),
        ];
        for text in ["Files", "Email", "Drive.files", "find_files"] {
            assert!(
                !Query::catalog(text, entries.into_iter()).is_category(),
                "{text}"
            );
        }
    }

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
