//! Slack's messages and files, reduced to what an agent reads, with names for IDs.

use std::collections::HashMap;

use chrono::{DateTime, Local, SecondsFormat};
use serde_json::{Value, json};

use crate::slack::object;

type Names = HashMap<String, String>;

pub fn messages<'a>(messages: impl IntoIterator<Item = &'a Value>, names: &Names) -> Value {
    let shown = messages.into_iter().map(|found| message(found, names));
    shown.collect()
}

pub fn message(message: &Value, names: &Names) -> Value {
    let name = |id: &Value| id.as_str().and_then(|id| names.get(id)).cloned();
    let user = &message["user"];
    let author = name(user)
        .or_else(|| message["username"].as_str().map(str::to_owned))
        .or_else(|| message["bot_profile"]["name"].as_str().map(str::to_owned));
    let reactions = items(&message["reactions"]).map(|reaction| {
        let users = items(&reaction["users"]).map(|id| name(id).map_or(id.clone(), Value::from));
        json!({ "emoji": reaction["name"], "count": reaction["count"], "from": users.collect::<Value>() })
    });
    let attachments = items(&message["attachments"]).map(|attachment| {
        let content = |key: &str| attachment[key].clone();
        let (text, blocks) = if !attachment["text"].as_str().unwrap_or_default().is_empty() {
            (content("text"), Value::Null)
        } else if attachment["blocks"].is_null() {
            (content("fallback"), Value::Null)
        } else {
            (Value::Null, content("blocks"))
        };
        object([
            ("pretext", content("pretext")),
            ("title", content("title")),
            ("text", text),
            ("blocks", blocks),
            ("fields", content("fields")),
            ("files", items(&attachment["files"]).map(file).collect()),
            ("url", content("from_url")),
        ])
    });
    let text = message["text"].as_str().unwrap_or_default();
    object([
        ("ts", message["ts"].clone()),
        ("time", time(&message["ts"])),
        ("user", author.map_or(Value::Null, Value::from)),
        ("user_id", user.clone()),
        ("subtype", message["subtype"].clone()),
        ("text", mentions(text, names).into()),
        // Apps can post a layout without any text to stand for it.
        (
            "blocks",
            if text.is_empty() {
                message["blocks"].clone()
            } else {
                Value::Null
            },
        ),
        ("files", items(&message["files"]).map(file).collect()),
        ("attachments", attachments.collect()),
        ("reactions", reactions.collect()),
        ("edited", (!message["edited"].is_null()).into()),
        ("thread_ts", message["thread_ts"].clone()),
        ("replies", message["reply_count"].clone()),
        ("link", message["permalink"].clone()),
    ])
}

pub fn file(file: &Value) -> Value {
    object([
        ("id", file["id"].clone()),
        ("name", file["name"].clone()),
        (
            "title",
            if file["title"] == file["name"] {
                Value::Null
            } else {
                file["title"].clone()
            },
        ),
        ("type", file["mimetype"].clone()),
        ("size", file["size"].clone()),
        ("alt_text", file["alt_txt"].clone()),
    ])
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
pub fn time(ts: &Value) -> Value {
    let seconds = match ts {
        Value::String(ts) => ts
            .split('.')
            .next()
            .and_then(|seconds| seconds.parse().ok()),
        other => other.as_i64(),
    };
    seconds
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .map(|time| {
            time.with_timezone(&Local)
                .to_rfc3339_opts(SecondsFormat::Secs, false)
        })
        .map_or(Value::Null, Value::from)
}

pub fn items(list: &Value) -> std::iter::Flatten<std::option::IntoIter<&Vec<Value>>> {
    list.as_array().into_iter().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_people_and_drop_what_is_empty() {
        let names = Names::from([("U1".into(), "Ada".into()), ("U2".into(), "Bo".into())]);
        let raw = json!({
            "type": "message", "ts": "1798667689.670389", "user": "U1", "team": "T1",
            "text": "hi <@U2> and <@U3>", "blocks": [{ "type": "rich_text" }],
            "reactions": [{ "name": "tada", "count": 2, "users": ["U2", "U3"] }],
            "files": [{ "id": "F1", "name": "a.png", "title": "a.png", "mimetype": "image/png", "size": 9 }],
        });
        assert_eq!(people_in(&raw), ["U1", "U2", "U3", "U2", "U3"]);
        let mut shown = message(&raw, &names);
        assert!(
            shown["time"].take().is_string(),
            "local time depends on the machine"
        );
        assert_eq!(
            shown,
            json!({
                "ts": "1798667689.670389", "time": null, "user": "Ada", "user_id": "U1",
                "text": "hi <@U2|Bo> and <@U3>",
                "reactions": [{ "emoji": "tada", "count": 2, "from": ["Bo", "U3"] }],
                "files": [{ "id": "F1", "name": "a.png", "type": "image/png", "size": 9 }],
            })
        );
    }
}
