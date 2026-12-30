//! Sync Blood Hex's settings with the bundles chezmoi tracks.
//!
//! Hex's portable bundle supplies shortcuts, vocabulary and replacements, because
//! T3 reads its dictionary there. `blood-settings.json` holds everything else and
//! wins over the converted values. `shared-settings.json` in the app's home keeps
//! the last shared value of each key, which tells a local edit from a shared one.
use crate::{
    hex_settings,
    portable_settings::{self, read_optional, write, xdg},
    settings_merge::{self, Side},
    util,
};
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

type Settings = BTreeMap<String, String>;
type Terms = BTreeMap<String, BTreeSet<String>>;

const SERVICE: &str = "blood-hex.service";
const VOCABULARY: &str = "vocab_v2_hexwords";
const REPLACEMENTS: &str = "replacements";
/// Shared through Hex's bundle, where T3 reads them.
const WORDS: [&str; 2] = [VOCABULARY, REPLACEMENTS];
/// Each machine keeps its own value.
const LOCAL: [&str; 4] = [
    "compute_device",
    "meetings_output_folder",
    "model_path",
    "onboarding_done",
];

#[derive(Subcommand)]
pub enum Operation {
    /// Merge the bundles before the service starts.
    Start,
    /// Save edits made in the app to the bundles; chezmoi re-add can then keep them.
    Capture {
        #[arg(long)]
        if_present: bool,
    },
    /// Apply bundle changes, restarting the app once it is idle.
    Sync {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        if_present: bool,
    },
}

struct Paths {
    home: PathBuf,
    hex: PathBuf,
    blood: PathBuf,
}

pub fn run(executable: &Path, action: Operation) -> Result<()> {
    let config = xdg("XDG_CONFIG_HOME", ".config")?.join("hex");
    let paths = Paths {
        home: PathBuf::from(std::env::var_os("HOME").context("HOME is unset")?).join(".blood-hex"),
        hex: config.join("portable-settings.json"),
        blood: config.join("blood-settings.json"),
    };
    let present = paths.home.join("history.sqlite").exists();
    match action {
        Operation::Start => {
            for bundle in [&paths.hex, &paths.blood] {
                if !bundle.exists() {
                    eprintln!(
                        "warning: {} is missing; starting with local settings. Run chezmoi apply",
                        bundle.display()
                    );
                    return Ok(());
                }
            }
            // Dictation matters more than fresh settings, so never block the app.
            if let Err(error) = apply(executable, &paths) {
                eprintln!(
                    "warning: starting with local settings, because syncing failed: {error:#}"
                );
            }
            Ok(())
        }
        Operation::Capture { if_present: true }
        | Operation::Sync {
            if_present: true, ..
        } if !present => Ok(()),
        Operation::Capture { .. } => capture(executable, &paths),
        Operation::Sync { dry_run, .. } => sync(executable, &paths, dry_run),
    }
}

fn wanted(executable: &Path, paths: &Paths) -> Result<Settings> {
    // Without it, the app's defaults would replace shared settings.
    ensure!(
        paths.blood.exists(),
        "missing {}; run chezmoi apply",
        paths.blood.display()
    );
    let hex = util::read(&paths.hex)?;
    let mut settings = convert(executable, &serde_json::from_str(&hex)?)?;
    settings.extend(blood_bundle(&paths.blood)?);
    Ok(settings)
}

fn blood_bundle(path: &Path) -> Result<Settings> {
    let bundle: Settings = read_optional(path)?
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()
        .with_context(|| format!("parse {}", path.display()))?
        .unwrap_or_default();
    for key in LOCAL.iter().chain(&WORDS) {
        ensure!(
            !bundle.contains_key(*key),
            "{} must not contain {key}",
            path.display()
        );
    }
    Ok(bundle)
}

/// Let the app convert Hex's preferences, in a throwaway profile.
fn convert(executable: &Path, hex: &Value) -> Result<Settings> {
    let root = tempfile::tempdir()?;
    let (legacy, profile) = (root.path().join("legacy"), root.path().join("profile"));
    std::fs::create_dir(&profile)?;
    write(&legacy.join("settings.json"), hex)?;
    util::command_output(
        Command::new(executable)
            .arg("--import-hex")
            .arg(&legacy)
            .env("HOME", root.path())
            .env("BLOOD_HEX_HOME", &profile),
    )?;
    let mut settings = stored(&profile)?;
    settings.retain(|key, _| !LOCAL.contains(&key.as_str()));
    Ok(settings)
}

fn stored(home: &Path) -> Result<Settings> {
    read_settings(&Connection::open_with_flags(
        home.join("history.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?)
}

fn read_settings(db: &Connection) -> Result<Settings> {
    db.prepare("SELECT key, value FROM settings")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()
        .context("read Blood Hex settings")
}

fn checkpoint(home: &Path) -> Result<Settings> {
    Ok(read_optional(&home.join("shared-settings.json"))?
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()?
        .unwrap_or_default())
}

fn save_checkpoint(home: &Path, old: &Settings, new: &Settings) -> Result<()> {
    if old != new {
        write(&home.join("shared-settings.json"), &json!(new))?;
    }
    Ok(())
}

fn terms(raw: &str) -> Result<Terms> {
    let value: Value = serde_json::from_str(raw).context("parse Blood Hex vocabulary")?;
    value["terms"]
        .as_array()
        .context("Blood Hex vocabulary has no terms")?
        .iter()
        .map(|entry| {
            let term = entry["term"]
                .as_str()
                .context("vocabulary entry has no term")?;
            let sounds = entry["soundsLike"].as_array().into_iter().flatten();
            Ok((
                term.to_owned(),
                sounds
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
            ))
        })
        .collect()
}

/// The app orders vocabulary and rules by when they were added, so compare content.
fn same(key: &str, left: Option<&String>, right: Option<&String>) -> bool {
    if left == right {
        return true;
    }
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    match key {
        VOCABULARY => matches!((terms(left), terms(right)), (Ok(l), Ok(r)) if l == r),
        REPLACEMENTS => {
            left.lines().collect::<BTreeSet<_>>() == right.lines().collect::<BTreeSet<_>>()
        }
        _ => false,
    }
}

/// What a sync does to the live settings.
#[derive(Debug, Default, PartialEq)]
struct Plan {
    /// New live values.
    set: Settings,
    /// Local edits that wait for re-add.
    kept: Vec<String>,
    /// Settings that both sides changed, where the shared value replaces this one.
    /// For a word, the whole local list.
    replaced: Settings,
    /// Words that both sides changed but could not be combined.
    unmerged: Vec<String>,
}

/// `merge_words` returns the settings for the bundle's words plus this machine's
/// edits, and the entries that both sides changed. It runs only when both sides
/// changed their words.
fn plan(
    live: &Settings,
    wanted: &Settings,
    base: &Settings,
    merge_words: impl Fn() -> Result<(Settings, Vec<String>)>,
) -> Plan {
    let mut plan = Plan::default();
    let mut words = None;
    for (key, value) in wanted {
        let (now, base) = (live.get(key), base.get(key));
        if same(key, now, Some(value)) {
            continue;
        }
        if same(key, base, Some(value)) {
            plan.kept.push(key.clone());
            continue;
        }
        let mut value = value;
        if !same(key, now, base) {
            if WORDS.contains(&key.as_str()) {
                match words.get_or_insert_with(&merge_words) {
                    Ok((words, overlaps)) => {
                        value = words.get(key).unwrap_or(value);
                        for path in overlaps {
                            let list = if path.starts_with("vocabulary") {
                                VOCABULARY
                            } else {
                                REPLACEMENTS
                            };
                            if let Some(old) = live.get(list) {
                                plan.replaced.insert(path.clone(), old.clone());
                            }
                        }
                    }
                    Err(error) => {
                        eprintln!(
                            "warning: keeping local {key}, because it cannot be merged: {error:#}"
                        );
                        plan.unmerged.push(key.clone());
                        continue;
                    }
                }
            } else if let Some(old) = now {
                plan.replaced.insert(key.clone(), old.clone());
            }
        }
        if !same(key, now, Some(value)) {
            plan.set.insert(key.clone(), value.clone());
        }
    }
    plan
}

fn plan_sync(
    executable: &Path,
    paths: &Paths,
    live: &Settings,
    wanted: &Settings,
    base: &Settings,
) -> Plan {
    plan(live, wanted, base, || {
        let mut hex = serde_json::from_str(&util::read(&paths.hex)?)?;
        let overlaps = merge_words(&mut hex, live, base, false)?;
        Ok((convert(executable, &hex)?, overlaps))
    })
}

/// Blood Hex caches its settings while running, so this only runs before it starts.
fn apply(executable: &Path, paths: &Paths) -> Result<()> {
    let wanted = wanted(executable, paths)?;
    let mut db = Connection::open_with_flags(
        paths.home.join("history.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let base = checkpoint(&paths.home)?;
    let live = read_settings(&tx)?;
    let plan = plan_sync(executable, paths, &live, &wanted, &base);
    // Overwriting an unsaved bundle in chezmoi also ends up here, so back up
    // every value that changes, not only those that both sides edited.
    let mut previous = plan.replaced.clone();
    for key in plan.set.keys() {
        if let Some(value) = live.get(key) {
            previous.insert(key.clone(), value.clone());
        }
    }
    let backup = paths.home.join("replaced-settings.json");
    if !previous.is_empty() {
        write(&backup, &json!(previous))?;
    }
    if !plan.replaced.is_empty() {
        eprintln!(
            "blood-hex-settings: both sides changed {}; took the shared value. The previous ones are in {}",
            names(plan.replaced.keys()),
            backup.display()
        );
    }
    for (key, value) in &plan.set {
        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
            [key, value],
        )?;
    }
    tx.commit()?;
    let mut shared = base.clone();
    // Merged words differ from the shared ones, so they still count as local edits.
    shared.extend(
        wanted
            .into_iter()
            .filter(|(key, _)| !plan.unmerged.contains(key)),
    );
    save_checkpoint(&paths.home, &base, &shared)
}

fn names<'a>(keys: impl IntoIterator<Item = &'a String>) -> String {
    let keys: Vec<_> = keys.into_iter().map(String::as_str).collect();
    keys.join(", ")
}

fn sync(executable: &Path, paths: &Paths, dry_run: bool) -> Result<()> {
    let wanted = wanted(executable, paths)?;
    let live = stored(&paths.home)?;
    let old = checkpoint(&paths.home)?;
    let mut base = old.clone();
    for (key, value) in &wanted {
        if same(key, live.get(key), Some(value)) {
            base.insert(key.clone(), value.clone());
        }
    }
    let plan = plan_sync(executable, paths, &live, &wanted, &base);
    let suffix = if dry_run { " (dry run)" } else { "" };
    if plan.set.is_empty() {
        eprintln!("blood-hex-settings: Equal{suffix}");
    } else {
        eprintln!(
            "blood-hex-settings: Apply {}{suffix}",
            names(plan.set.keys())
        );
    }
    if !plan.replaced.is_empty() {
        eprintln!(
            "blood-hex-settings: both sides changed {}; the shared value wins",
            names(plan.replaced.keys())
        );
    }
    if !plan.kept.is_empty() {
        eprintln!(
            "blood-hex-settings: keeping local edits until chezmoi re-add: {}",
            names(&plan.kept)
        );
    }
    if dry_run {
        return Ok(());
    }
    save_checkpoint(&paths.home, &old, &base)?;
    if plan.set.is_empty() || !service_active()? {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while let Some(reason) = busy(&paths.home.join("ctl.sock")) {
        if Instant::now() >= deadline {
            eprintln!(
                "warning: Blood Hex is busy ({reason}); its new settings apply when {SERVICE} next starts"
            );
            return Ok(());
        }
        sleep(Duration::from_secs(1));
    }
    util::run("systemctl", &["--user", "restart", SERVICE])
}

fn service_active() -> Result<bool> {
    Ok(Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", SERVICE])
        .status()?
        .success())
}

/// Why a restart would interrupt the user, or `None` when nothing is in progress.
fn busy(socket: &Path) -> Option<String> {
    let check = || -> Result<Option<String>> {
        let state: Value = serde_json::from_str(&ask(socket, "state --json")?)?;
        let meeting: Value = serde_json::from_str(&ask(socket, "meeting status --json")?)?;
        let capture = ask(socket, "capture status")?;
        Ok(if state["mode"] != "hidden" {
            Some(format!("dictation is {}", state["mode"]))
        } else if meeting["state"] != "idle" {
            Some(format!("meeting is {}", meeting["state"]))
        } else if !capture.starts_with("phase=idle ") {
            Some(format!("screen capture: {}", capture.trim()))
        } else {
            None
        })
    };
    check().unwrap_or_else(|error| Some(format!("cannot read its state: {error:#}")))
}

fn ask(socket: &Path, request: &str) -> Result<String> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(format!("{request}\n").as_bytes())?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    Ok(reply)
}

/// Records captured values as shared, even before chezmoi saves the bundles.
/// Otherwise changing a setting back would look like no local edit at all, and
/// the captured value would replace it.
fn capture(executable: &Path, paths: &Paths) -> Result<()> {
    let live = stored(&paths.home)?;
    let base = checkpoint(&paths.home)?;
    let mut blood = blood_bundle(&paths.blood)?;
    let old = blood.clone();
    let mut shared = base.clone();
    let mut unknown = Vec::new();
    for (key, value) in &live {
        if WORDS.contains(&key.as_str()) || LOCAL.contains(&key.as_str()) {
            continue;
        }
        // chezmoi pushes what it saves, so a setting is shared only once reviewed.
        if !base.contains_key(key) && !blood.contains_key(key) {
            unknown.push(key.as_str());
        } else if !same(key, Some(value), base.get(key)) {
            blood.insert(key.clone(), value.clone());
            shared.insert(key.clone(), value.clone());
        }
    }
    if !unknown.is_empty() {
        eprintln!(
            "warning: Blood Hex settings that are not shared: {}. Add them to {} to share them",
            unknown.join(", "),
            paths.blood.display()
        );
    }
    if blood != old {
        eprintln!("blood-hex-settings: Capture");
        write(&paths.blood, &json!(blood))?;
    }
    save_checkpoint(&paths.home, &base, &shared)?;
    if WORDS
        .iter()
        .all(|key| same(key, live.get(*key), base.get(*key)))
    {
        return Ok(());
    }
    if let Err(error) = capture_words(executable, paths, &live, &base) {
        eprintln!("warning: Blood Hex's vocabulary and replacements stay local: {error:#}");
        return Ok(());
    }
    let mut with_words = shared.clone();
    for key in WORDS {
        if let Some(value) = live.get(key) {
            with_words.insert(key.to_owned(), value.clone());
        }
    }
    save_checkpoint(&paths.home, &shared, &with_words)?;
    // Otherwise the next Hex capture would restore Hex 3's older words.
    hex_settings::run(portable_settings::Operation::Sync {
        dry_run: false,
        no_capture: false,
        force_apply: false,
        if_present: true,
    })
}

fn capture_words(executable: &Path, paths: &Paths, live: &Settings, base: &Settings) -> Result<()> {
    if let Some(finds) = rule_finds(live) {
        let vocabulary = live.get(VOCABULARY).map(|raw| terms(raw)).transpose()?;
        for term in vocabulary.unwrap_or_default().keys() {
            if !finds.contains(&term.to_lowercase()) {
                eprintln!(
                    "warning: Blood Hex will recreate the deleted rule for {term:?}; delete the vocabulary term instead"
                );
            }
        }
    }
    let original: Value = serde_json::from_str(&util::read(&paths.hex)?)?;
    let mut hex = original.clone();
    let overlaps = merge_words(&mut hex, live, base, true)?;
    if hex == original {
        return Ok(());
    }
    // The bundle may also hold words that never reached this app.
    let (converted, live, base) = (
        words(&convert(executable, &hex)?)?,
        words(live)?,
        words(base)?,
    );
    for name in ["vocabulary", "replacements"] {
        let entries = |words: &Value| words[name].as_array().cloned().unwrap_or_default();
        let (converted, base) = (entries(&converted), entries(&base));
        for entry in entries(&live) {
            ensure!(
                base.contains(&entry) || converted.contains(&entry),
                "Hex's bundle cannot represent {entry}"
            );
        }
    }
    if !overlaps.is_empty() {
        eprintln!(
            "blood-hex-settings: both sides changed {}; took this computer's value",
            names(&overlaps)
        );
    }
    eprintln!("blood-hex-settings: Capture vocabulary and replacements");
    write(&paths.hex, &hex)
}

/// What each of the app's replacement rules looks for.
fn rule_finds(settings: &Settings) -> Option<BTreeSet<String>> {
    let rules = settings.get(REPLACEMENTS)?.lines();
    Some(
        rules
            .filter_map(|line| line.split_once("=>"))
            .map(|(find, _)| find.trim_start_matches('~').to_lowercase())
            .collect(),
    )
}

/// The app's words in the shape of Hex's bundle.
fn words(settings: &Settings) -> Result<Value> {
    let mut terms = settings
        .get(VOCABULARY)
        .map_or_else(|| Ok(Terms::new()), |raw| terms(raw))?;
    // The app derives a rule from each spelling, so a missing rule was deleted.
    // Drop its spelling, or the next conversion would derive the rule again.
    // The app escapes some characters in rules; leave those spellings alone.
    if let Some(finds) = rule_finds(settings) {
        for sounds in terms.values_mut() {
            sounds.retain(|sound| {
                sound.contains(['\\', ';', '=', '\n', '\r'])
                    || finds.contains(&sound.to_lowercase())
            });
        }
    }
    // The app stores the rules it derives from vocabulary next to the user's own.
    let derived = |find: &str, output: &str| {
        terms.get(output).is_some_and(|sounds| {
            let find = find.to_lowercase();
            find == output.to_lowercase() || sounds.iter().any(|s| s.to_lowercase() == find)
        })
    };
    let mut replacements = Vec::new();
    for line in settings
        .get(REPLACEMENTS)
        .map_or("", String::as_str)
        .lines()
    {
        let (find, output) = line
            .split_once("=>")
            .with_context(|| format!("unexpected replacement rule {line:?}"))?;
        if derived(find, output) {
            continue;
        }
        if find.starts_with('~') || find.contains('\\') || output.contains('\\') {
            bail!("Hex has no equivalent for the replacement rule {find:?}");
        }
        replacements.push(json!({"matched_phrase": find, "output": output}));
    }
    let vocabulary: Vec<_> = terms
        .iter()
        .map(|(term, sounds)| json!({"sounds_like": sounds, "term": term}))
        .collect();
    Ok(json!({"vocabulary": vocabulary, "replacements": replacements}))
}

/// A bundle entry as `words` writes it: a bare term has no other spellings.
fn normalized(entry: &Value) -> Value {
    let mut entry = match entry.as_str() {
        Some(term) => json!({"sounds_like": [], "term": term}),
        None => entry.clone(),
    };
    if let Some(Value::Array(sounds)) = entry.get_mut("sounds_like") {
        sounds.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        sounds.dedup();
    }
    entry
}

/// Combine the bundle's words with this machine's edits, leaving other entries as
/// written. Returns the entries that both sides changed.
fn merge_words(
    hex: &mut Value,
    live: &Settings,
    base: &Settings,
    live_wins: bool,
) -> Result<Vec<String>> {
    const LISTS: [(&str, &str); 2] = [
        ("vocabulary", "/vocabulary"),
        (
            "replacements",
            "/dictation_processing/default_mode/replacements",
        ),
    ];
    let (live, base) = (words(live)?, words(base)?);
    let mut overlaps = Vec::new();
    for (name, pointer) in LISTS {
        let list = hex
            .pointer_mut(pointer)
            .and_then(Value::as_array_mut)
            .with_context(|| format!("Hex's bundle has no {name}"))?;
        let written: Vec<_> = list.iter().map(normalized).collect();
        let bundle = json!({name: written});
        let base = json!({name: base[name]});
        let live = json!({name: live[name]});
        let (local, shared) = (Side::new(&base, &live), Side::new(&base, &bundle));
        let (winner, other) = if live_wins {
            (local, shared)
        } else {
            (shared, local)
        };
        let merged = settings_merge::merge(winner, other, &mut overlaps)
            .context("merged words are empty")?;
        let mut merged = merged[name].as_array().cloned().unwrap_or_default();
        let id = |entry: &Value| entry.get("term").or(entry.get("matched_phrase")).cloned();
        merged.sort_by_key(|entry| {
            let known = written.iter().position(|old| id(old) == id(entry));
            known.unwrap_or(written.len())
        });
        *list = merged
            .into_iter()
            .map(|entry| {
                let known = written.iter().position(|old| *old == entry);
                known.map_or(entry, |index| list[index].clone())
            })
            .collect();
    }
    Ok(overlaps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::executable;

    fn settings(pairs: &[(&str, &str)]) -> Settings {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn database(home: &Path, pairs: &[(&str, &str)]) -> Result<Connection> {
        let db = Connection::open(home.join("history.sqlite"))?;
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")?;
        for (key, value) in pairs {
            set(&db, key, value)?;
        }
        Ok(db)
    }

    fn set(db: &Connection, key: &str, value: &str) -> Result<()> {
        db.execute(
            "INSERT OR REPLACE INTO settings VALUES (?1, ?2)",
            [key, value],
        )?;
        Ok(())
    }

    #[test]
    fn edits_on_two_machines_merge() -> Result<()> {
        let base = settings(&[("hotkey", "A"), ("anchor", "top"), (REPLACEMENTS, "a=>b")]);
        let live = settings(&[
            ("model_path", "local"),
            ("hotkey", "B"),
            ("anchor", "left"),
            (REPLACEMENTS, "a=>b\nlocal=>1"),
        ]);
        let wanted = settings(&[
            ("hotkey", "A"),
            ("anchor", "bottom"),
            ("added", "1"),
            (REPLACEMENTS, "a=>b\nshared=>1"),
        ]);
        let merged = "a=>b\nshared=>1\nlocal=>1";
        let mut expected = Plan {
            set: settings(&[("anchor", "bottom"), ("added", "1"), (REPLACEMENTS, merged)]),
            kept: vec!["hotkey".into()],
            replaced: settings(&[("anchor", "left")]),
            unmerged: vec![],
        };
        assert_eq!(
            plan(&live, &wanted, &base, || Ok((
                settings(&[(REPLACEMENTS, merged)]),
                vec![]
            ))),
            expected
        );
        // Words that cannot be combined stay as they are; the rest still syncs.
        expected.set.remove(REPLACEMENTS);
        expected.unmerged.push(REPLACEMENTS.into());
        assert_eq!(plan(&live, &wanted, &base, || bail!("no")), expected);
        Ok(())
    }

    #[test]
    fn start_replaces_a_conflicting_edit_and_backs_it_up() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = Paths {
            home: dir.path().to_owned(),
            hex: dir.path().join("hex.json"),
            blood: dir.path().join("blood.json"),
        };
        let db = database(&paths.home, &[("model_path", "local"), ("anchor", "left")])?;
        save_checkpoint(
            &paths.home,
            &Settings::new(),
            &settings(&[("anchor", "top")]),
        )?;
        write(&paths.hex, &json!({}))?;
        write(&paths.blood, &json!({"anchor": "bottom"}))?;
        // Stands in for the app, which creates an empty profile here.
        let app = dir.path().join("app");
        executable(
            &app,
            "#!/bin/sh\ncp \"$0.sqlite\" \"$BLOOD_HEX_HOME/history.sqlite\"\n",
        );
        let template = tempfile::tempdir()?;
        drop(database(template.path(), &[])?);
        std::fs::copy(
            template.path().join("history.sqlite"),
            dir.path().join("app.sqlite"),
        )?;
        apply(&app, &paths)?;
        assert_eq!(
            read_settings(&db)?,
            settings(&[("model_path", "local"), ("anchor", "bottom")])
        );
        assert_eq!(checkpoint(&paths.home)?, settings(&[("anchor", "bottom")]));
        assert_eq!(
            util::read(&paths.home.join("replaced-settings.json"))?.trim(),
            "{\n  \"anchor\": \"left\"\n}"
        );
        Ok(())
    }

    #[test]
    fn capture_shares_reviewed_edits_and_a_later_change_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = Paths {
            home: dir.path().to_owned(),
            hex: dir.path().join("hex.json"),
            blood: dir.path().join("blood.json"),
        };
        let db = database(
            &paths.home,
            &[("model_path", "local"), ("hud_height", "28")],
        )?;
        save_checkpoint(
            &paths.home,
            &Settings::new(),
            &settings(&[("hud_height", "28"), ("hotkey", "A")]),
        )?;
        set(&db, "hud_height", "30")?;
        set(&db, "new_secret", "x")?;
        // Words did not change, so the app must not be asked to convert anything.
        let unused = dir.path().join("app");
        executable(&unused, "#!/bin/sh\nexit 1\n");
        capture(&unused, &paths)?;
        assert_eq!(
            blood_bundle(&paths.blood)?,
            settings(&[("hud_height", "30")])
        );
        set(&db, "hud_height", "28")?;
        let kept = plan(
            &stored(&paths.home)?,
            &blood_bundle(&paths.blood)?,
            &checkpoint(&paths.home)?,
            || unreachable!(),
        );
        assert_eq!(kept.set, Settings::new());
        capture(&unused, &paths)?;
        assert_eq!(
            blood_bundle(&paths.blood)?,
            settings(&[("hud_height", "28")])
        );
        Ok(())
    }

    #[test]
    fn deleting_a_derived_rule_drops_its_spelling() -> Result<()> {
        let vocabulary = json!({"terms": [{"term": "Hex", "soundsLike": ["X", "Hecks"]}]});
        let with = |rules| {
            settings(&[
                (VOCABULARY, vocabulary.to_string().as_str()),
                (REPLACEMENTS, rules),
            ])
        };
        let mut hex = json!({
            "vocabulary": [{"sounds_like": ["X", "Hecks"], "term": "Hex"}],
            "dictation_processing": {"default_mode": {"replacements": []}},
        });
        let base = with("hex=>Hex\nX=>Hex\nHecks=>Hex");
        merge_words(&mut hex, &with("hex=>Hex\nHecks=>Hex"), &base, true)?;
        assert_eq!(
            hex["vocabulary"],
            json!([{"sounds_like": ["Hecks"], "term": "Hex"}])
        );
        Ok(())
    }

    #[test]
    fn edited_words_reach_the_hex_bundle_without_derived_rules() -> Result<()> {
        let vocabulary = |terms: Value| json!({"version": 1, "terms": terms}).to_string();
        let base = settings(&[
            (REPLACEMENTS, "Tiffy=>T3\nold=>gone\nbevy=>Bevy\nBVY=>Bevy"),
            (
                VOCABULARY,
                &vocabulary(json!([{"term": "Bevy", "soundsLike": ["BVY"]}])),
            ),
        ]);
        let live = settings(&[
            (
                REPLACEMENTS,
                "Tiffy=>T3\nfoo=>bar\nblood hex=>Blood Hex\nBlood X=>Blood Hex",
            ),
            (
                VOCABULARY,
                &vocabulary(json!([{"term": "Blood Hex", "soundsLike": ["Blood X"]}])),
            ),
        ]);
        let mut hex = json!({
            "vocabulary": ["Nushell", {"sounds_like": ["BVY"], "term": "Bevy"}],
            "dictation_processing": {"default_mode": {"replacements": [
                {"matched_phrase": "Tiffy", "output": "T3"},
                {"matched_phrase": "old", "output": "gone"},
            ]}},
        });
        merge_words(&mut hex, &live, &base, true)?;
        let expected = json!({
            "vocabulary": ["Nushell", {"sounds_like": ["Blood X"], "term": "Blood Hex"}],
            "dictation_processing": {"default_mode": {"replacements": [
                {"matched_phrase": "Tiffy", "output": "T3"},
                {"matched_phrase": "foo", "output": "bar"},
            ]}},
        });
        assert_eq!(hex, expected);
        // Capturing again before chezmoi keeps the bundle must not duplicate anything.
        merge_words(&mut hex, &live, &base, true)?;
        assert_eq!(hex, expected);
        Ok(())
    }

    #[test]
    fn a_word_edited_on_both_sides_has_one_winner() -> Result<()> {
        let base = settings(&[(REPLACEMENTS, "a=>base\nkeep=>1")]);
        let live = settings(&[(REPLACEMENTS, "a=>local\nkeep=>1\nmine=>1")]);
        let rule = |find: &str, output: &str| json!({"matched_phrase": find, "output": output});
        for (live_wins, winner) in [(false, "shared"), (true, "local")] {
            let mut hex = json!({"vocabulary": [], "dictation_processing": {"default_mode": {
                "replacements": [rule("a", "shared"), rule("keep", "1"), rule("theirs", "1")]}}});
            let overlaps = merge_words(&mut hex, &live, &base, live_wins)?;
            assert_eq!(overlaps, ["replacements[a].output"]);
            assert_eq!(
                hex["dictation_processing"]["default_mode"]["replacements"],
                json!([
                    rule("a", winner),
                    rule("keep", "1"),
                    rule("theirs", "1"),
                    rule("mine", "1")
                ])
            );
        }
        Ok(())
    }
}
