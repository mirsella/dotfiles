//! Three-way sync of an app's JSON settings file with a portable bundle that
//! chezmoi tracks. Private and device-local fields stay in place; only an
//! explicit, recursively checked allowlist crosses machines.
use crate::util;
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub enum Operation {
    /// Export current preferences; chezmoi re-add can then save the bundle.
    Capture {
        #[arg(long)]
        if_present: bool,
    },
    /// Three-way sync. Conflicting live and repository edits require a choice.
    Sync {
        #[arg(long)]
        dry_run: bool,
        /// Do not capture live-only edits (used by chezmoi apply and login).
        #[arg(long)]
        no_capture: bool,
        /// Resolve conflicts in favor of the portable bundle; back up live data.
        #[arg(long)]
        force_apply: bool,
        #[arg(long)]
        if_present: bool,
    },
}

/// One app's settings policy. The allowlist has `settings` rules and named
/// `definitions`: `true` admits a scalar, `[rule]` an array whose elements all
/// pass, an object its listed keys (`"*"` matches any other key), and a string
/// names a definition.
pub struct App {
    /// Display name in messages.
    pub name: &'static str,
    /// The command users run to resolve conflicts.
    pub command: &'static str,
    pub allowlist: &'static str,
    /// Accept a value for a named definition before its structure is checked.
    pub special: fn(definition: &str, value: &Value) -> Option<Value>,
    /// Reject selected preferences that are not portable after all.
    pub check: fn(&Value) -> Result<()>,
    /// Make values the app omits on save explicit in exported preferences.
    pub export: fn(&mut Value),
    /// Normalize a bundle the same way, where whole arrays are compared.
    pub normalize: fn(&mut Value),
}

pub struct Paths {
    pub live: PathBuf,
    pub bundle: PathBuf,
    pub state: PathBuf,
}

pub fn xdg(variable: &str, fallback: &str) -> Result<PathBuf> {
    if let Some(path) = env::var_os(variable).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    Ok(PathBuf::from(env::var_os("HOME").context("HOME is unset")?).join(fallback))
}

pub fn run(app: &App, paths: &Paths, action: Operation) -> Result<()> {
    fs::create_dir_all(&paths.state)?;
    let lock = fs::File::create(paths.state.join("lock"))?;
    lock.lock()?;
    execute(app, paths, action)
}

pub(crate) fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

pub(crate) fn parse(path: &Path, bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice(bytes).with_context(|| format!("parse {}", path.display()))
}

pub(crate) fn write(path: &Path, value: &Value) -> Result<()> {
    fs::create_dir_all(path.parent().context("settings path has no parent")?)?;
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    util::atomic_write(path, &bytes)
}

impl App {
    fn select(
        &self,
        value: &Value,
        rule: &Value,
        definitions: &Value,
        path: &str,
    ) -> Result<Value> {
        let name = self.name;
        if let Some(definition) = rule.as_str() {
            if let Some(value) = (self.special)(definition, value) {
                return Ok(value);
            }
            return self.select(value, &definitions[definition], definitions, path);
        }
        match (value, rule) {
            (Value::Object(values), Value::Object(rules)) => {
                let mut result = serde_json::Map::new();
                for (key, child) in values {
                    if let Some(rule) = rules.get(key).or_else(|| rules.get("*")) {
                        result.insert(
                            key.clone(),
                            self.select(child, rule, definitions, &format!("{path}.{key}"))?,
                        );
                    }
                }
                Ok(Value::Object(result))
            }
            (Value::Array(values), Value::Array(rules)) if rules.len() == 1 => {
                let result = Value::Array(
                    values
                        .iter()
                        .map(|v| self.select(v, &rules[0], definitions, path))
                        .collect::<Result<_>>()?,
                );
                // Arrays are replaced, not recursively merged. Never erase private or
                // newly introduced fields inside an array element as a side effect.
                ensure!(&result == value, "unreviewed fields in {name} array {path}");
                Ok(result)
            }
            (_, Value::Bool(true)) if !value.is_object() && !value.is_array() => Ok(value.clone()),
            _ => bail!("unexpected {name} setting structure at {path}"),
        }
    }

    pub(crate) fn portable(&self, value: &Value) -> Result<Value> {
        ensure!(
            value.is_object(),
            "{} settings must be an object",
            self.name
        );
        let policy: Value = serde_json::from_str(self.allowlist)
            .with_context(|| format!("embedded {} allowlist", self.name))?;
        let result = self.select(
            value,
            &policy["settings"],
            &policy["definitions"],
            "settings",
        )?;
        (self.check)(&result)?;
        Ok(result)
    }

    pub(crate) fn live_preferences(&self, value: &Value) -> Result<Value> {
        let mut selected = self.portable(value)?;
        (self.export)(&mut selected);
        Ok(selected)
    }

    pub(crate) fn plan(
        &self,
        live: &Value,
        wanted: &Value,
        base: Option<&Value>,
        no_capture: bool,
        force: bool,
    ) -> Result<Plan> {
        if same_managed(live, wanted, wanted) {
            return Ok(Plan::Equal);
        }
        if force || base.is_none_or(|base| same_managed(base, live, wanted)) {
            return Ok(Plan::Apply);
        }
        if base.is_some_and(|base| same_managed(base, wanted, wanted)) {
            return Ok(if no_capture {
                Plan::Preserve
            } else {
                Plan::Capture
            });
        }
        bail!(
            "{} preferences changed both locally and in the bundle; use {} capture for live-wins, or sync --force-apply for bundle-wins",
            self.name,
            self.command
        )
    }
}

fn merge(target: &mut Value, source: &Value) {
    if let (Some(target), Some(source)) = (target.as_object_mut(), source.as_object()) {
        for (key, value) in source {
            merge(target.entry(key).or_insert(Value::Null), value);
        }
    } else {
        *target = source.clone();
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Plan {
    Equal,
    Capture,
    Preserve,
    Apply,
}

// Compare only managed keys, without allocating filtered copies of either tree.
pub(crate) fn same_managed(left: &Value, right: &Value, template: &Value) -> bool {
    match (left, right, template) {
        (Value::Object(left), Value::Object(right), Value::Object(template)) => template
            .iter()
            .all(|(key, rule)| match (left.get(key), right.get(key)) {
                (Some(left), Some(right)) => same_managed(left, right, rule),
                (None, None) => true,
                _ => false,
            }),
        _ => left == right,
    }
}

pub(crate) fn execute(app: &App, paths: &Paths, action: Operation) -> Result<()> {
    let (name, command) = (app.name, app.command);
    let (required, if_present) = match &action {
        Operation::Capture { if_present } => (&paths.live, *if_present),
        Operation::Sync { if_present, .. } => (&paths.bundle, *if_present),
    };
    let Some(input) = read_optional(required)? else {
        ensure!(
            if_present,
            "missing {name} settings file {}",
            required.display()
        );
        return Ok(());
    };
    let input = parse(required, &input)?;
    let checkpoint = paths.state.join("baseline.json");
    match action {
        Operation::Capture { .. } => {
            let live = app.live_preferences(&input)?;
            eprintln!("{command}: Capture");
            write(&paths.bundle, &live)?;
            write(&checkpoint, &live)
        }
        Operation::Sync {
            dry_run,
            no_capture,
            force_apply,
            ..
        } => {
            let mut wanted = input;
            ensure!(
                app.portable(&wanted)? == wanted,
                "{name} portable bundle contains unapproved fields"
            );
            (app.normalize)(&mut wanted);
            let original = read_optional(&paths.live)?;
            let mut raw = original
                .as_deref()
                .map(|bytes| parse(&paths.live, bytes))
                .transpose()?
                .unwrap_or_else(|| json!({}));
            let mut live = app.live_preferences(&raw)?;
            let base = read_optional(&checkpoint)?
                .map(|bytes| app.live_preferences(&parse(&checkpoint, &bytes)?))
                .transpose()?;
            let decision = app.plan(&live, &wanted, base.as_ref(), no_capture, force_apply)?;
            eprintln!(
                "{command}: {decision:?}{}",
                if dry_run { " (dry run)" } else { "" }
            );
            if dry_run || decision == Plan::Preserve {
                return Ok(());
            }
            match decision {
                Plan::Apply => {
                    merge(&mut raw, &wanted);
                    // The app also saves settings: reject a stale snapshot before writing.
                    ensure!(
                        read_optional(&paths.live)? == original,
                        "{name} settings changed during sync; retry"
                    );
                    if let Some(bytes) = original {
                        util::atomic_write(&paths.state.join("before-apply.json"), &bytes)?;
                    }
                    write(&paths.live, &raw)?;
                    merge(&mut live, &wanted);
                }
                Plan::Capture => write(&paths.bundle, &live)?,
                Plan::Equal => {}
                Plan::Preserve => unreachable!(),
            }
            if base.as_ref() != Some(&live) {
                write(&checkpoint, &live)?;
            }
            Ok(())
        }
    }
}
