//! Slack's own documentation of its methods, read when it is needed so it is never out of date.

use std::cmp::Reverse;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rmcp::schemars::{self, JsonSchema};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::OnceCell;

/// Most methods a search returns.
const MAX_FOUND: usize = 10;

pub struct Docs {
    http: reqwest::Client,
    url: String,
    methods: OnceCell<Vec<Method>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Method {
    pub name: String,
    pub summary: String,
}

impl Docs {
    pub fn new(url: &str) -> Self {
        Self {
            http: reqwest::Client::new(),
            url: url.to_owned(),
            methods: OnceCell::new(),
        }
    }

    pub async fn methods(&self) -> Result<&[Method]> {
        let methods = self.methods.get_or_try_init(|| async {
            let list = self.read("").await?;
            let methods: Vec<_> = list.lines().filter_map(method).collect();
            ensure!(!methods.is_empty(), "Slack's list of methods has changed");
            Ok(methods)
        });
        Ok(methods.await?)
    }

    /// What an agent needs to call a method: its arguments, how it behaves and what it answers.
    pub async fn page(&self, method: &str) -> Result<String> {
        Ok(essentials(
            &self.read(&format!("/{}", method.to_lowercase())).await?,
        ))
    }

    async fn read(&self, page: &str) -> Result<String> {
        let request = self.http.get(format!("{}{page}.md", self.url));
        let answer = request.timeout(Duration::from_secs(30)).send().await;
        let page = async { answer?.error_for_status()?.text().await };
        page.await.context("reading Slack's documentation")
    }
}

/// The methods about the words of `query`, best first: a word in the name says more than one in
/// the summary.
pub fn matching(methods: &[Method], query: &str) -> Vec<Method> {
    let wanted: Vec<_> = words(query).filter(|word| word.len() > 2).collect();
    let score = |method: &Method| -> usize {
        let name = method.name.to_lowercase();
        let summary: Vec<_> = words(&method.summary).collect();
        let points = wanted.iter().map(|word| {
            // Slack's names for them.
            let also = match word.as_str() {
                "channel" => "conversation",
                "remind" | "reminder" => "todo",
                "add" => "create",
                word => word,
            };
            if name.contains(word) || name.contains(also) {
                3
            } else if summary
                .iter()
                .any(|said| said.starts_with(word) || said.starts_with(also))
            {
                2
            } else {
                0
            }
        });
        points.sum()
    };
    let mut found: Vec<_> = methods
        .iter()
        // The first need an Enterprise organization's own token, the others no longer work.
        .filter(|method| !method.name.starts_with("admin."))
        .filter(|method| !method.name.starts_with("reminders."))
        .map(|method| (score(method), method))
        .collect();
    found.sort_by_key(|(score, method)| (Reverse(*score), method.name.len()));
    let best = found.first().map_or(0, |(score, _)| *score);
    let close = found.into_iter().take_while(|(score, _)| score * 2 > best);
    let close = close.take(MAX_FOUND);
    close.map(|(_, method)| method.clone()).collect()
}

/// Lower case and without the s of a plural.
fn words(text: &str) -> impl Iterator<Item = String> {
    let words = text.split(|c: char| !c.is_alphanumeric());
    words
        .map(str::to_lowercase)
        .map(|word| match word.strip_suffix('s') {
            Some(one) if one.len() > 2 => one.to_owned(),
            _ => word,
        })
}

/// `| [pins.add](https://docs.slack.dev/reference/methods/pins.add.md) | Pins an item. |`
fn method(row: &str) -> Option<Method> {
    let (name, rest) = row.strip_prefix("| [")?.split_once("](")?;
    let (_, summary) = rest.split_once(") | ")?;
    Some(Method {
        name: name.to_owned(),
        summary: summary.trim_end_matches([' ', '|']).to_owned(),
    })
}

/// A page without how to call Slack, which this server does, and the errors, which name themselves.
fn essentials(page: &str) -> String {
    let (head, body) = page.split_once("\n## ").unwrap_or((page, ""));
    let mut kept = String::new();
    if head.contains("\n  bot: [") && !head.contains("\n  user: [") {
        kept += "Only a bot can call this method, so Slack refuses it here.\n";
    }
    // Between the title and the first section stands whether the method is deprecated.
    let notice = head.split_once("\n# ").map_or("", |(_, title)| title);
    for line in notice.lines().skip(1) {
        if !line.is_empty() && line != "DocsCall generator" {
            kept += line;
            kept.push('\n');
        }
    }
    let mut in_section = false;
    let mut in_token = false;
    let mut code: Option<String> = None;
    for line in format!("## {body}").lines() {
        let fence = line.starts_with("```");
        if let Some(example) = &mut code {
            if !fence {
                *example += line;
                example.push('\n');
                continue;
            }
            // An example says as much on one line.
            let short = serde_json::from_str::<Value>(example).map(|value| format!("{value}\n"));
            let example = short.unwrap_or_else(|_| std::mem::take(example));
            if in_section && !in_token {
                kept += &format!("```\n{example}```\n");
            }
            code = None;
            continue;
        }
        if fence {
            code = Some(String::new());
            continue;
        }
        if let Some(section) = line.strip_prefix("## ") {
            in_section = !section.starts_with("Facts") && !section.starts_with("Errors");
        }
        if line.starts_with('#') || line.starts_with("**`") {
            in_token = line.starts_with("**`token`**");
        }
        if in_section && !in_token && !line.is_empty() && line != "* * *" {
            kept += line.split(" {#").next().unwrap_or(line);
            kept.push('\n');
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_keep_what_a_call_needs() {
        let page = "---\nscopes:\n  bot: [\"pins:write\"]\n  user: [\"pins:write\"]\n---\n\
            # pins.add\n\nDeprecated\n\nDocsCall generator\n\n## Facts {#facts}\n\n```\ncurl\n```\n\n## Arguments {#arguments}\n\n\
            **`token`**`string`Required\n\nA token.\n\n**`channel`**`string`Required\n\nWhere.\n\n\
            ## Response {#response}\n\n```json\n{\n  \"ok\": true\n}\n```\n\n```\nnot json\n```\n\n\
            ## Errors {#errors}\n\n`fatal_error`\n\n## More {#more}\n\nLast.\n";
        assert_eq!(
            essentials(page),
            "Deprecated\n## Arguments\n**`channel`**`string`Required\nWhere.\n## Response\n\
             ```\n{\"ok\":true}\n```\n```\nnot json\n```\n## More\nLast.\n"
        );
        let bots = page.replace("  user: [\"pins:write\"]\n", "");
        assert!(essentials(&bots).starts_with("Only a bot can call this method"));
    }

    #[test]
    fn searches_prefer_the_methods_named_after_the_words() {
        let methods = [
            "| [admin.users.list](https://x/admin.users.list.md) | List users on a workspace |",
            "| [conversations.archive](https://x/c.md) | Archives a conversation. |",
            "| [reminders.add](https://x/reminders.add.md) | Creates a reminder. |",
            "| [todos.create](https://x/todos.create.md) | Creates a to-do for the user. |",
            "| [users.list](https://x/users.list.md) | Lists all users in a Slack team. |",
            "| [users.profile.set](https://x/users.profile.set.md) | Set a user's custom status. |",
            "| Name | Description |",
        ]
        .map(method);
        let methods: Vec<_> = methods.into_iter().flatten().collect();
        let names = |query: &str| -> Vec<_> {
            let found = matching(&methods, query).into_iter();
            found.map(|method| method.name).collect()
        };
        assert_eq!(names("list users"), ["users.list"]);
        assert_eq!(names("set my status"), ["users.profile.set"]);
        assert_eq!(names("archive channels"), ["conversations.archive"]);
        assert_eq!(names("add a reminder"), ["todos.create"]);
        assert!(names("nothing like it").is_empty() && names("").is_empty());
    }
}
