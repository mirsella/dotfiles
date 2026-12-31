//! Slack's Web API as one user, plus the names and links people use for its IDs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures_util::{StreamExt, stream};
use reqwest::{StatusCode, Url, header, multipart};
use rmcp::schemars::{self, JsonSchema};
use serde::Serialize;
use serde_json::{Value, json};
use serde_with::skip_serializing_none;
use tokio::sync::{Mutex, MutexGuard, OnceCell};

use crate::view::{self, string, text};

/// Longest wait Slack may ask for before a call gives up and says so.
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_secs(60);
/// Most items Slack returns on one page of a list.
const PAGE: u32 = 1000;
/// How long a list of people or channels is good for. Slack allows few calls for them.
pub const RECENT: Duration = Duration::from_secs(600);
/// With more people to name than this, one list costs less than asking for each.
const FEW: usize = 20;
/// Calls made at the same time.
pub const AT_ONCE: usize = 8;
pub const ALL_TYPES: &str = "public_channel,private_channel,mpim,im";

pub struct Slack {
    http: reqwest::Client,
    api: String,
    /// Where files are served from. Nowhere else may see the token.
    files: Url,
    token: String,
    workspace: OnceCell<String>,
    people: Mutex<Known<Person>>,
    /// IDs of the channels, by name.
    channels: Mutex<Known<String>>,
}

pub struct Known<T> {
    pub all: HashMap<String, T>,
    listed: Option<Instant>,
}

impl<T> Known<T> {
    fn is_recent(&self, age: Duration) -> bool {
        self.listed.is_some_and(|listed| listed.elapsed() < age)
    }

    fn list(&mut self, all: impl Iterator<Item = (String, T)>) {
        self.all = all.collect();
        self.listed = Some(Instant::now());
    }
}

impl<T> Default for Known<T> {
    fn default() -> Self {
        Self {
            all: HashMap::new(),
            listed: None,
        }
    }
}

#[skip_serializing_none]
#[derive(Clone, Serialize, JsonSchema)]
pub struct Person {
    pub id: String,
    pub handle: String,
    pub name: String,
    pub real_name: Option<String>,
    pub title: Option<String>,
    pub email: Option<String>,
    pub bot: Option<bool>,
    pub deactivated: Option<bool>,
}

impl Person {
    fn new(user: &Value) -> Self {
        let profile = &user["profile"];
        let (handle, real_name) = (string(&user["name"]), text(&profile["real_name"]));
        Self {
            id: string(&user["id"]),
            name: text(&profile["display_name"])
                .or_else(|| real_name.clone())
                .unwrap_or_else(|| handle.clone()),
            handle,
            real_name,
            title: text(&profile["title"]),
            email: text(&profile["email"]),
            bot: (user["is_bot"] == true).then_some(true),
            deactivated: (user["deleted"] == true).then_some(true),
        }
    }

    /// Everything the person is found by.
    pub fn labels(&self) -> impl Iterator<Item = String> {
        let known = [&self.real_name, &self.title, &self.email];
        [&self.handle, &self.name]
            .into_iter()
            .chain(known.into_iter().flatten())
            .map(|label| label.to_lowercase())
    }

    fn is_called(&self, name: &str) -> bool {
        let names = [
            Some(&self.handle),
            Some(&self.name),
            self.real_name.as_ref(),
        ];
        let mut names = names.into_iter().flatten();
        names.any(|known| known.to_lowercase() == name)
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
            channels: Mutex::default(),
        })
    }

    /// Calls a Web API method and returns its answer, or Slack's reason for refusing.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_with_files(method, params, &BTreeMap::new()).await
    }

    /// Calls a method that takes the content of files, given as the arguments they are for.
    pub async fn call_with_files(
        &self,
        method: &str,
        params: Value,
        files: &BTreeMap<String, PathBuf>,
    ) -> Result<Value> {
        let form = form(params)?;
        let mut waited = Duration::ZERO;
        let response = loop {
            let request = self.http.post(format!("{}/{method}", self.api));
            let request = request.timeout(patience(0)).bearer_auth(&self.token);
            let request = if files.is_empty() {
                request.form(&form)
            } else {
                let mut parts = multipart::Form::new();
                for (key, value) in &form {
                    parts = parts.text(key.clone(), value.clone());
                }
                for (key, path) in files {
                    parts = parts.file(key.clone(), path).await?;
                }
                request.multipart(parts)
            };
            let response = request.send().await?;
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

    /// Everyone in the workspace, from a list no older than `age`.
    pub async fn people(&self, age: Duration) -> Result<MutexGuard<'_, Known<Person>>> {
        let mut people = self.people.lock().await;
        if !people.is_recent(age) {
            let users = self.list("users.list", "members", json!({})).await?;
            let listed = users.iter().map(Person::new);
            people.list(listed.map(|person| (person.id.clone(), person)));
        }
        Ok(people)
    }

    /// The name of everyone who wrote, reacted to or is mentioned in the messages, or whom the
    /// direct messages are with.
    pub async fn names<'a>(
        &self,
        messages: impl IntoIterator<Item = &'a Value>,
    ) -> Result<HashMap<String, String>> {
        let ids: HashSet<&str> = messages.into_iter().flat_map(view::people_in).collect();
        let mut people = self.people.lock().await;
        let unknown = |people: &Known<Person>| -> Vec<String> {
            let ids = ids.iter().filter(|id| !people.all.contains_key(**id));
            ids.map(|id| (*id).to_owned()).collect()
        };
        if unknown(&people).len() > FEW {
            drop(people);
            people = self.people(RECENT).await?;
        }
        let asked = stream::iter(unknown(&people))
            .map(async |id| {
                let answer = self.call("users.info", json!({ "user": id })).await;
                (id, answer)
            })
            .buffer_unordered(AT_ONCE);
        for (id, answer) in asked.collect::<Vec<_>>().await {
            match answer {
                Ok(answer) => {
                    people.all.insert(id, Person::new(&answer["user"]));
                }
                Err(error) => eprintln!("no name for {id}: {error:#}"),
            }
        }
        let names = ids
            .into_iter()
            .filter_map(|id| Some((id.to_owned(), people.all.get(id)?.name.clone())));
        Ok(names.collect())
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
        for age in [RECENT, Duration::ZERO] {
            let mut channels = self.channels.lock().await;
            if !channels.is_recent(age) {
                let params =
                    json!({ "types": "public_channel,private_channel", "exclude_archived": true });
                let listed = self.list("conversations.list", "channels", params).await?;
                let listed = listed
                    .iter()
                    .map(|channel| (string(&channel["name"]), string(&channel["id"])));
                channels.list(listed);
            }
            if let Some(id) = channels.all.get(name) {
                return Ok(id.clone());
            }
        }
        bail!("no channel is named {name}; use @name for a direct message")
    }

    async fn person(&self, name: &str) -> Result<String> {
        let wanted = name.to_lowercase();
        for age in [RECENT, Duration::ZERO] {
            let people = self.people(age).await?;
            let found: Vec<_> = people
                .all
                .values()
                .filter(|person| person.deactivated.is_none() && person.is_called(&wanted))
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
    if reason == "not_allowed_token_type" {
        reason += ", this method does not take a user's token";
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
