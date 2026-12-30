//! Three-way merge of JSON settings that two computers edited independently.
//! Edits to different settings combine. Only two different edits to the same
//! setting need a winner, which the caller chooses and reports.
use crate::util;
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value};
use std::path::Path;

/// Lists whose entries merge by identity. Order carries no meaning in these;
/// every other list is one setting.
const KEYED: [&str; 3] = ["vocabulary", "replacements", "projects"];

/// One side of a merge: its value now, and when both sides last agreed.
#[derive(Clone, Copy)]
pub struct Side<'a> {
    pub base: Option<&'a Value>,
    pub now: Option<&'a Value>,
}

impl<'a> Side<'a> {
    pub fn new(base: &'a Value, now: &'a Value) -> Self {
        Self {
            base: Some(base),
            now: Some(now),
        }
    }

    fn child(self, key: &str) -> Self {
        Self {
            base: self.base.and_then(|value| value.get(key)),
            now: self.now.and_then(|value| value.get(key)),
        }
    }
}

/// Merge both sides. Where they changed the same setting differently, `winner`
/// decides and the setting's path is added to `overlaps`.
pub fn merge(winner: Side, other: Side, overlaps: &mut Vec<String>) -> Option<Value> {
    merge_at(winner, other, "", overlaps)
}

fn merge_at(winner: Side, other: Side, path: &str, overlaps: &mut Vec<String>) -> Option<Value> {
    if winner.now == other.now || other.now == other.base {
        return winner.now.cloned();
    }
    if winner.now == winner.base {
        return other.now.cloned();
    }
    if let (Some(Value::Object(left)), Some(Value::Object(right))) = (winner.now, other.now) {
        let mut result = Map::new();
        for key in left
            .keys()
            .chain(right.keys().filter(|key| !left.contains_key(*key)))
        {
            let path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            if let Some(value) = merge_at(winner.child(key), other.child(key), &path, overlaps) {
                result.insert(key.clone(), value);
            }
        }
        return Some(Value::Object(result));
    }
    if KEYED.contains(&path.rsplit('.').next().unwrap_or(path))
        && let Some(value) = merge_entries(winner, other, path, overlaps)
    {
        return Some(value);
    }
    overlaps.push(path.to_owned());
    winner.now.cloned()
}

fn merge_entries(
    winner: Side,
    other: Side,
    path: &str,
    overlaps: &mut Vec<String>,
) -> Option<Value> {
    let winner_base = winner.base.map_or(Some(Vec::new()), by_identity)?;
    let other_base = other.base.map_or(Some(Vec::new()), by_identity)?;
    let (winner_now, other_now) = (by_identity(winner.now?)?, by_identity(other.now?)?);
    let added = other_now
        .iter()
        .filter(|(id, _)| find(&winner_now, id).is_none());
    let mut merged = Vec::new();
    for (id, _) in winner_now.iter().chain(added) {
        let value = merge_at(
            Side {
                base: find(&winner_base, id),
                now: find(&winner_now, id),
            },
            Side {
                base: find(&other_base, id),
                now: find(&other_now, id),
            },
            &format!("{path}[{id}]"),
            overlaps,
        );
        merged.extend(value.map(|value| (*id, value)));
    }
    // T3 captures projects in this order, so keep it to compare equal.
    if path.ends_with("projects") {
        merged.sort_by_key(|(id, _)| *id);
    }
    Some(Value::Array(
        merged.into_iter().map(|(_, value)| value).collect(),
    ))
}

type Entries<'a> = Vec<(&'a str, &'a Value)>;

fn find<'a>(entries: &Entries<'a>, id: &str) -> Option<&'a Value> {
    entries
        .iter()
        .find(|(other, _)| *other == id)
        .map(|(_, value)| *value)
}

/// `None` when an entry has no identity or shares it with another one.
fn by_identity(list: &Value) -> Option<Entries<'_>> {
    let mut entries = Entries::new();
    for entry in list.as_array()? {
        let id = entry.as_str().or_else(|| {
            ["term", "matched_phrase", "workspace_root"]
                .iter()
                .find_map(|key| entry[*key].as_str())
        })?;
        if find(&entries, id).is_some() {
            return None;
        }
        entries.push((id, entry));
    }
    Some(entries)
}

/// Git merge driver for the tracked bundles. `chezmoi update` rebases, so
/// `theirs` is the later save and wins where both changed the same setting.
pub fn git_driver(base: &Path, ours: &Path, theirs: &Path) -> Result<()> {
    let read = |path: &Path| -> Result<Option<Value>> {
        let text = util::read(path)?;
        if text.trim().is_empty() {
            return Ok(None);
        }
        let value: Value =
            serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        ensure!(value.is_object(), "{} is not an object", path.display());
        Ok(Some(value))
    };
    let (base, current, theirs) = (read(base)?, read(ours)?, read(theirs)?);
    let mut overlaps = Vec::new();
    let merged = merge(
        Side {
            base: base.as_ref(),
            now: theirs.as_ref(),
        },
        Side {
            base: base.as_ref(),
            now: current.as_ref(),
        },
        &mut overlaps,
    )
    .context("both versions of the settings are empty")?;
    if !overlaps.is_empty() {
        eprintln!(
            "merge-settings: both computers changed {}; keeping the later save, Git has the other",
            overlaps.join(", ")
        );
    }
    let mut bytes = serde_json::to_vec_pretty(&merged)?;
    bytes.push(b'\n');
    // Git reads the result from this temporary file and keeps the real mode.
    std::fs::write(ours, bytes).with_context(|| format!("write {}", ours.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn separate_edits_combine_and_the_winner_takes_shared_ones() {
        let base = json!({"height": 1, "sound": true, "gone": 1, "args": ["a"],
            "vocabulary": ["Nushell", {"term": "Bevy", "sounds_like": ["BVY"]}, "old"]});
        let left = json!({"height": 2, "sound": true, "gone": 1, "args": ["b"],
            "vocabulary": ["Nushell", {"term": "Bevy", "sounds_like": ["BVY"]}, "left"]});
        let right = json!({"height": 3, "sound": false, "args": ["c"],
            "vocabulary": ["Nushell", {"term": "Bevy", "sounds_like": ["Bevvy"]}, "old", "right"]});
        let mut overlaps = Vec::new();
        assert_eq!(
            merge(
                Side::new(&base, &left),
                Side::new(&base, &right),
                &mut overlaps
            ),
            Some(json!({"height": 2, "sound": false, "args": ["b"],
                "vocabulary": ["Nushell", {"term": "Bevy", "sounds_like": ["Bevvy"]}, "left", "right"]}))
        );
        overlaps.sort();
        assert_eq!(overlaps, ["args", "height"]);
    }

    #[test]
    fn git_driver_merges_neighbouring_lines() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = |name: &str, value: Value| -> Result<_> {
            let path = dir.path().join(name);
            std::fs::write(&path, value.to_string())?;
            Ok(path)
        };
        let base = file("base", json!({"a": 1, "b": 1}))?;
        let ours = file("ours", json!({"a": 2, "b": 1}))?;
        let theirs = file("theirs", json!({"a": 1, "b": 2}))?;
        git_driver(&base, &ours, &theirs)?;
        assert_eq!(
            serde_json::from_str::<Value>(&util::read(&ours)?)?,
            json!({"a": 2, "b": 2})
        );
        std::fs::write(&theirs, "<<<<<<<")?;
        assert!(git_driver(&base, &ours, &theirs).is_err());
        Ok(())
    }
}
