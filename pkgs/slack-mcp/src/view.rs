//! Slack's messages and files, reduced to what an agent reads, with names for IDs.

use std::collections::HashMap;

use chrono::{DateTime, Local, SecondsFormat};
use rmcp::schemars::{self, JsonSchema};
use serde::Serialize;
use serde_json::Value;
use serde_with::skip_serializing_none;

type Names = HashMap<String, String>;

#[skip_serializing_none]
#[derive(Debug, PartialEq, Serialize, JsonSchema)]
pub struct Message {
    pub ts: String,
    pub time: Option<String>,
    pub user: Option<String>,
    pub user_id: Option<String>,
    pub subtype: Option<String>,
    pub text: Option<String>,
    /// Only for a message without text.
    pub blocks: Option<Value>,
    pub files: Option<Vec<File>>,
    pub attachments: Option<Vec<Attachment>>,
    pub reactions: Option<Vec<Reaction>>,
    pub edited: Option<bool>,
    pub thread_ts: Option<String>,
    pub replies: Option<u64>,
    pub link: Option<String>,
}

#[skip_serializing_none]
#[derive(Debug, PartialEq, Serialize, JsonSchema)]
pub struct File {
    pub id: String,
    pub name: Option<String>,
    /// Only if it is not the name.
    pub title: Option<String>,
    pub r#type: Option<String>,
    pub size: Option<u64>,
    pub alt_text: Option<String>,
}

#[skip_serializing_none]
#[derive(Debug, PartialEq, Serialize, JsonSchema)]
pub struct Attachment {
    pub pretext: Option<String>,
    pub title: Option<String>,
    pub text: Option<String>,
    /// Only for an attachment without text.
    pub blocks: Option<Value>,
    pub fields: Option<Value>,
    pub files: Option<Vec<File>>,
    pub url: Option<String>,
}

#[derive(Debug, PartialEq, Serialize, JsonSchema)]
pub struct Reaction {
    pub emoji: String,
    pub count: u64,
    pub from: Vec<String>,
}

pub fn messages<'a>(messages: impl IntoIterator<Item = &'a Value>, names: &Names) -> Vec<Message> {
    let shown = messages.into_iter().map(|found| message(found, names));
    shown.collect()
}

pub fn message(message: &Value, names: &Names) -> Message {
    let name = |id: &Value| Some(names.get(id.as_str()?)?.clone());
    let attachments = items(&message["attachments"]).map(|attachment| {
        let written = text(&attachment["text"]);
        let blocks = given(&attachment["blocks"]).filter(|_| written.is_none());
        let fallback = || text(&attachment["fallback"]).filter(|_| blocks.is_none());
        Attachment {
            pretext: text(&attachment["pretext"]),
            title: text(&attachment["title"]),
            text: written.or_else(fallback),
            fields: given(&attachment["fields"]),
            files: some(items(&attachment["files"]).map(file)),
            url: text(&attachment["from_url"]),
            blocks,
        }
    });
    let reactions = items(&message["reactions"]).map(|reaction| Reaction {
        emoji: string(&reaction["name"]),
        count: reaction["count"].as_u64().unwrap_or_default(),
        from: items(&reaction["users"])
            .map(|id| name(id).unwrap_or_else(|| string(id)))
            .collect(),
    });
    let written = text(&message["text"]);
    Message {
        ts: string(&message["ts"]),
        time: time(&message["ts"]),
        user: name(&message["user"])
            .or_else(|| text(&message["username"]))
            .or_else(|| text(&message["bot_profile"]["name"])),
        user_id: text(&message["user"]),
        subtype: text(&message["subtype"]),
        // Apps can post a layout without any text to stand for it.
        blocks: given(&message["blocks"]).filter(|_| written.is_none()),
        text: written
            .map(|text| mentions(&without_file_links(text, message), names))
            .filter(|text| !text.is_empty()),
        files: some(items(&message["files"]).map(file)),
        attachments: some(attachments),
        reactions: some(reactions),
        edited: (!message["edited"].is_null()).then_some(true),
        thread_ts: text(&message["thread_ts"]),
        replies: message["reply_count"].as_u64(),
        link: text(&message["permalink"]),
    }
}

pub fn file(file: &Value) -> File {
    File {
        id: string(&file["id"]),
        name: text(&file["name"]),
        title: text(&file["title"]).filter(|title| file["name"] != **title),
        r#type: text(&file["mimetype"]),
        size: file["size"].as_u64(),
        alt_text: text(&file["alt_txt"]),
    }
}

/// What people call a conversation: a channel's name, or who a direct message is with.
pub fn title(channel: &Value, names: &Names) -> String {
    match channel["user"].as_str() {
        Some(user) => format!("@{}", names.get(user).map_or(user, String::as_str)),
        None => string(&channel["name"]),
    }
}

pub fn people_in(message: &Value) -> Vec<&str> {
    let reacted = items(&message["reactions"]).flat_map(|reaction| items(&reaction["users"]));
    let written = std::iter::once(&message["user"])
        .chain(reacted)
        .filter_map(Value::as_str);
    let mentioned = message["text"]
        .as_str()
        .unwrap_or_default()
        .split("<@")
        .skip(1);
    written
        .chain(mentioned.filter_map(|rest| rest.split(['>', '|']).next()))
        .collect()
}

/// Drops the invisible links that attach files to a message, as send_message writes them.
fn without_file_links(text: String, message: &Value) -> String {
    let links = items(&message["files"]).filter_map(|file| file["permalink"].as_str());
    let shown = links.fold(text, |text, link| text.replace(&format!("<{link}| >"), ""));
    shown.trim_end().to_owned()
}

/// `<@U123>` becomes `<@U123|name>`, which Slack still reads as the same mention.
fn mentions(text: &str, names: &Names) -> String {
    let mut parts = text.split("<@");
    let mut shown = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        shown += "<@";
        match part.split_once('>') {
            Some((id, rest)) if names.contains_key(id) => {
                shown += &format!("{id}|{}>{rest}", names[id]);
            }
            _ => shown += part,
        }
    }
    shown
}

/// A message's timestamp, or a file's creation date, as local time.
pub fn time(ts: &Value) -> Option<String> {
    let seconds = match ts {
        Value::String(ts) => ts.split('.').next()?.parse().ok()?,
        other => other.as_i64()?,
    };
    let time = DateTime::from_timestamp(seconds, 0)?.with_timezone(&Local);
    Some(time.to_rfc3339_opts(SecondsFormat::Secs, false))
}

pub fn items(list: &Value) -> std::iter::Flatten<std::option::IntoIter<&Vec<Value>>> {
    list.as_array().into_iter().flatten()
}

pub fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// Text that says something.
pub fn text(value: &Value) -> Option<String> {
    Some(string(value)).filter(|text| !text.is_empty())
}

fn given(value: &Value) -> Option<Value> {
    (!value.is_null()).then(|| value.clone())
}

fn some<T>(found: impl Iterator<Item = T>) -> Option<Vec<T>> {
    let found: Vec<_> = found.collect();
    (!found.is_empty()).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn messages_name_people_and_drop_what_is_empty() {
        let names = Names::from([("U1".into(), "Ada".into()), ("U2".into(), "Bo".into())]);
        let raw = json!({
            "type": "message", "ts": "1798667689.670389", "user": "U1", "team": "T1",
            "text": "hi <@U2> and <@U3> <https://x/F1| >", "blocks": [{ "type": "rich_text" }],
            "reactions": [{ "name": "tada", "count": 2, "users": ["U2", "U3"] }],
            "files": [{ "id": "F1", "name": "a.png", "title": "a.png", "mimetype": "image/png", "size": 9,
                         "permalink": "https://x/F1" }],
        });
        assert_eq!(people_in(&raw), ["U1", "U2", "U3", "U2", "U3"]);
        let mut shown = message(&raw, &names);
        assert!(
            shown.time.take().is_some(),
            "local time depends on the machine"
        );
        assert_eq!(
            json!(shown),
            json!({
                "ts": "1798667689.670389", "user": "Ada", "user_id": "U1",
                "text": "hi <@U2|Bo> and <@U3>",
                "reactions": [{ "emoji": "tada", "count": 2, "from": ["Bo", "U3"] }],
                "files": [{ "id": "F1", "name": "a.png", "type": "image/png", "size": 9 }],
            })
        );
    }
}
