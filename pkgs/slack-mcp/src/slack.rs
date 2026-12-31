//! Slack's Web API as one user, plus the names and links people use for its IDs.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{StatusCode, Url, header};
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, MutexGuard, OnceCell};

use crate::view;

/// Longest wait Slack may ask for before a call gives up and says so.
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_secs(60);
/// Most items Slack returns on one page of a list.
const PAGE: u32 = 1000;
pub const ALL_TYPES: &str = "public_channel,private_channel,mpim,im";

pub struct Slack {
    http: reqwest::Client,
    api: String,
    /// Where files are served from. Nowhere else may see the token.
    files: Url,
    token: String,
    workspace: OnceCell<String>,
    people: Mutex<HashMap<String, Person>>,
}

pub struct Person {
    pub id: String,
    pub handle: String,
    pub name: String,
    pub real_name: String,
    pub title: String,
    pub email: String,
    pub bot: bool,
    pub deactivated: bool,
}

impl Person {
    fn new(user: &Value) -> Self {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let profile = &user["profile"];
        let (handle, real_name) = (text(&user["name"]), text(&profile["real_name"]));
        let name = [&profile["display_name"], &profile["real_name"]]
            .into_iter()
            .map(text)
            .find(|name| !name.is_empty())
            .unwrap_or_else(|| handle.clone());
        Self {
            id: text(&user["id"]),
            handle,
            name,
            real_name,
            title: text(&profile["title"]),
            email: text(&profile["email"]),
            bot: user["is_bot"] == true,
            deactivated: user["deleted"] == true,
        }
    }

    fn is_called(&self, name: &str) -> bool {
        [&self.handle, &self.name, &self.real_name]
            .into_iter()
            .any(|known| known.to_lowercase() == name)
    }
}

/// Where a tool should act: a conversation, or one message in it.
#[derive(Debug, Default, PartialEq)]
pub struct Place {
    pub channel: String,
    pub ts: Option<String>,
    pub thread_ts: Option<String>,
}

impl Slack {
    pub fn new(api: &str, files: &str, token: String) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .build()?,
            api: api.to_owned(),
            files: files.parse()?,
            token,
            workspace: OnceCell::new(),
            people: Mutex::default(),
        })
    }

    /// Calls a Web API method and returns its answer, or Slack's reason for refusing.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let form = form(params)?;
        let request = || {
            self.http
                .post(format!("{}/{method}", self.api))
                .timeout(patience(0))
                .bearer_auth(&self.token)
                .form(&form)
        };
        let mut waited = Duration::ZERO;
        let response = loop {
            let response = request().send().await?;
            if response.status() != StatusCode::TOO_MANY_REQUESTS {
                break response;
            }
            let wait = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|seconds| seconds.to_str().ok()?.parse().ok())
                .map(Duration::from_secs)
                .context("Slack limited the rate without saying for how long")?;
            waited += wait;
            if waited > MAX_RATE_LIMIT_WAIT {
                bail!("{method}: rate limited, try again in {} s", wait.as_secs());
            }
            eprintln!("{method}: rate limited, waiting {} s", wait.as_secs());
            tokio::time::sleep(wait).await;
        };
        let status = response.status();
        let answer: Value = response
            .json()
            .await
            .with_context(|| format!("{method}: Slack answered {status} without JSON"))?;
        if answer["ok"] != true {
            bail!("{method}: {}", refusal(&answer));
        }
        Ok(answer)
    }

    /// Every item under `key` across a list method's pages.
    pub async fn list(&self, method: &str, key: &str, mut params: Value) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        params["limit"] = PAGE.into();
        loop {
            let mut page = self.call(method, params.clone()).await?;
            if let Value::Array(found) = page[key].take() {
                items.extend(found);
            }
            match next_cursor(&page) {
                Some(cursor) => params["cursor"] = cursor.into(),
                None => return Ok(items),
            }
        }
    }

    pub async fn file(&self, id: &str) -> Result<Value> {
        let mut answer = self.call("files.info", json!({ "file": id })).await?;
        Ok(answer["file"].take())
    }

    /// Fetches a file's content. The token goes with it, so only to where Slack keeps files.
    pub async fn content(&self, url: &str, size: u64) -> Result<reqwest::Response> {
        let url: Url = url.parse()?;
        if url.origin() != self.files.origin() {
            bail!("the file is hosted outside Slack, at {url}");
        }
        let request = self.http.get(url).timeout(patience(size));
        let response = request.bearer_auth(&self.token).send().await?;
        // Without access, Slack redirects to the workspace's login page.
        let served = response.url();
        let host = served.host_str().unwrap_or_default();
        if served.origin() != self.files.origin() && !host.ends_with(".slack-edge.com") {
            bail!("Slack asked for a login instead of serving the file");
        }
        Ok(response.error_for_status()?)
    }

    pub async fn upload(&self, url: &str, file: tokio::fs::File, size: u64) -> Result<()> {
        // The address itself is the permission to upload, so it stays out of errors.
        self.http
            .post(url)
            .timeout(patience(size))
            .header(header::CONTENT_LENGTH, size)
            .body(file)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(reqwest::Error::without_url)?;
        Ok(())
    }

    /// The workspace's address, which message links start with.
    pub async fn workspace(&self) -> Result<&str> {
        let url = self.workspace.get_or_try_init(|| async {
            let me = self.call("auth.test", json!({})).await?;
            let url = me["url"].as_str().context("auth.test: no workspace URL")?;
            anyhow::Ok(url.to_owned())
        });
        Ok(url.await?)
    }

    /// Everyone in the workspace, asked again when `fresh`.
    pub async fn people(&self, fresh: bool) -> Result<MutexGuard<'_, HashMap<String, Person>>> {
        let mut people = self.people.lock().await;
        if fresh || people.is_empty() {
            let users = self.list("users.list", "members", json!({})).await?;
            let known = users.iter().map(Person::new);
            people.extend(known.map(|person| (person.id.clone(), person)));
        }
        Ok(people)
    }

    /// The name of everyone who wrote, reacted to or is mentioned in the messages.
    pub async fn names<'a>(
        &self,
        messages: impl IntoIterator<Item = &'a Value>,
    ) -> Result<HashMap<String, String>> {
        let ids: HashSet<&str> = messages.into_iter().flat_map(view::people_in).collect();
        let mut people = self.people(false).await?;
        let mut names = HashMap::new();
        for id in ids {
            if !people.contains_key(id) {
                // Someone who joined since, or a guest from a shared channel.
                match self.call("users.info", json!({ "user": id })).await {
                    Ok(answer) => {
                        people.insert(id.to_owned(), Person::new(&answer["user"]));
                    }
                    Err(error) => eprintln!("no name for {id}: {error:#}"),
                }
            }
            if let Some(person) = people.get(id) {
                names.insert(id.to_owned(), person.name.clone());
            }
        }
        Ok(names)
    }

    /// Finds the conversation or message meant by an ID, `#channel`, `@person` or link.
    pub async fn place(&self, target: &str) -> Result<Place> {
        let target = target.trim();
        if target.starts_with("https://") {
            return parse_link(target).with_context(|| format!("{target} is not a message link"));
        }
        let channel = match target.strip_prefix('@') {
            Some(name) => self.direct_message(&self.person(name).await?).await?,
            None if is_id(target, "CDG") => target.to_owned(),
            None if is_id(target, "UW") => self.direct_message(target).await?,
            None => self.channel(target.trim_start_matches('#')).await?,
        };
        Ok(Place {
            channel,
            ..Place::default()
        })
    }

    async fn direct_message(&self, user: &str) -> Result<String> {
        let answer = self
            .call("conversations.open", json!({ "users": user }))
            .await?;
        let id = answer["channel"]["id"].as_str();
        Ok(id
            .context("conversations.open: no conversation")?
            .to_owned())
    }

    async fn channel(&self, name: &str) -> Result<String> {
        let params = json!({ "types": "public_channel,private_channel", "exclude_archived": true });
        let channels = self.list("conversations.list", "channels", params).await?;
        channels
            .iter()
            .find(|channel| channel["name"] == name)
            .and_then(|channel| Some(channel["id"].as_str()?.to_owned()))
            .with_context(|| format!("no channel is named {name}; use @name for a direct message"))
    }

    async fn person(&self, name: &str) -> Result<String> {
        let wanted = name.to_lowercase();
        for fresh in [false, true] {
            let people = self.people(fresh).await?;
            let found: Vec<_> = people
                .values()
                .filter(|person| !person.deactivated && person.is_called(&wanted))
                .collect();
            match found[..] {
                [] => {}
                [person] => return Ok(person.id.clone()),
                _ => {
                    let ids: Vec<_> = found
                        .iter()
                        .map(|person| format!("{} (@{})", person.id, person.handle))
                        .collect();
                    bail!("several people are called {name}: {}", ids.join(", "));
                }
            }
        }
        bail!("nobody is called {name}")
    }
}

/// How long to wait for a request that carries this many bytes: 100 kB/s is slow enough.
fn patience(bytes: u64) -> Duration {
    Duration::from_secs(60 + bytes / 100_000)
}

/// Slack takes every argument as a form field, with lists and objects as JSON in it.
fn form(params: Value) -> Result<Vec<(String, String)>> {
    let Value::Object(params) = params else {
        bail!("params must be an object");
    };
    Ok(params
        .into_iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| match value {
            Value::String(text) => (key, text),
            other => (key, other.to_string()),
        })
        .collect())
}

fn refusal(answer: &Value) -> String {
    let mut reason = answer["error"]
        .as_str()
        .unwrap_or("unknown error")
        .to_owned();
    if let Some(needed) = answer["needed"].as_str() {
        reason += &format!(", the Slack app needs the {needed} scope");
    }
    for detail in view::items(&answer["response_metadata"]["messages"]) {
        reason += &format!("; {}", detail.as_str().unwrap_or_default());
    }
    reason
}

pub fn next_cursor(page: &Value) -> Option<String> {
    let cursor = page["response_metadata"]["next_cursor"].as_str()?;
    (!cursor.is_empty()).then(|| cursor.to_owned())
}

fn is_id(text: &str, kinds: &str) -> bool {
    text.len() >= 9
        && text.starts_with(|kind| kinds.contains(kind))
        && text
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

pub fn link(workspace: &str, channel: &str, ts: &str, thread_ts: Option<&str>) -> String {
    let thread = thread_ts.map(|thread| format!("?thread_ts={thread}&cid={channel}"));
    let ts = ts.replace('.', "");
    format!(
        "{workspace}archives/{channel}/p{ts}{}",
        thread.unwrap_or_default()
    )
}

/// `https://team.slack.com/archives/C123/p1700000000123456?thread_ts=1700000000.000100`
fn parse_link(link: &str) -> Option<Place> {
    let url: reqwest::Url = link.parse().ok()?;
    let path: Vec<_> = url.path_segments()?.collect();
    let ["archives", channel, message] = path[..] else {
        return None;
    };
    let digits = message.strip_prefix('p')?;
    let (seconds, fraction) = digits.split_at_checked(digits.len().checked_sub(6)?)?;
    let thread_ts = url.query_pairs().find(|(key, _)| key == "thread_ts");
    Some(Place {
        channel: channel.to_owned(),
        ts: Some(format!("{seconds}.{fraction}")),
        thread_ts: thread_ts.map(|(_, ts)| ts.into_owned()),
    })
}

/// An object without the entries that say nothing.
pub fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    let said = |value: &Value| match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        _ => true,
    };
    let entries = entries.into_iter().filter(|(_, value)| said(value));
    Value::Object(
        entries
            .map(|(key, value)| (key.to_owned(), value))
            .collect::<Map<_, _>>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_name_a_message_and_its_thread() {
        let place = |link: &str| parse_link(link).unwrap();
        assert_eq!(
            place("https://team.slack.com/archives/C08M5GUJXR8/p1798667689670389"),
            Place {
                channel: "C08M5GUJXR8".into(),
                ts: Some("1798667689.670389".into()),
                thread_ts: None,
            }
        );
        let reply = link(
            "https://team.slack.com/",
            "C1",
            "1798667690.000100",
            Some("1798667689.670389"),
        );
        assert_eq!(place(&reply).ts.as_deref(), Some("1798667690.000100"));
        assert_eq!(
            place(&reply).thread_ts.as_deref(),
            Some("1798667689.670389")
        );
        assert_eq!(parse_link("https://team.slack.com/files/U1/F1/a.png"), None);
    }

    #[test]
    fn arguments_become_form_fields() {
        let fields = form(json!({ "a": "x", "b": true, "c": [1, 2], "d": null })).unwrap();
        let field = |key: &str, value: &str| (key.to_owned(), value.to_owned());
        assert_eq!(
            fields,
            [field("a", "x"), field("b", "true"), field("c", "[1,2]")]
        );
    }
}
