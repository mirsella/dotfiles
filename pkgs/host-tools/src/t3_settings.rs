use crate::t3_defaults::{Defaults, DefaultsStatus};
use crate::util;
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Subcommand)]
pub enum Operation {
    /// Refresh the local portable bundle for chezmoi re-add.
    Capture {
        #[arg(long)]
        output: Option<PathBuf>,
        /// Skip capture unless T3 is running (for the chezmoi hook).
        #[arg(long)]
        if_running: bool,
    },
    /// Merge a portable bundle into T3, preserving credentials and device-local state.
    Apply {
        #[arg(long)]
        input: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        /// Reset missing managed keys for legacy v1 bundles (automatic for v2 snapshots).
        #[arg(long)]
        remove_absent: bool,
    },
    /// Reconcile live T3 settings with the portable bundle in either direction.
    ///
    /// When only one side changed since the last sync, that side wins. When
    /// both changed, sync does nothing and exits nonzero; resolve it with
    /// --force-apply (bundle wins) or --force-capture (live wins). With
    /// --no-capture, live-only changes are reported and left for `chezmoi
    /// re-add`. Every overwrite and conflict is archived under
    /// ~/.local/state/agent-tools/t3-settings-history/ for recovery.
    Sync {
        #[arg(long)]
        input: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        /// Overwrite live settings with the bundle to resolve a conflict (bundle wins).
        #[arg(long, conflicts_with = "force_capture")]
        force_apply: bool,
        /// Overwrite the bundle with live settings to resolve a conflict (live wins).
        #[arg(long, conflicts_with = "force_apply")]
        force_capture: bool,
        /// Sync legacy v1 bundles across desktop/server version skew without default pruning.
        #[arg(long)]
        allow_version_mismatch: bool,
        /// Do not write live changes into the portable bundle (for the chezmoi apply hook).
        #[arg(long, conflicts_with = "force_capture")]
        no_capture: bool,
        /// Skip sync when T3 is not running (for the chezmoi apply hook).
        #[arg(long)]
        if_running: bool,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u32,
    client: Value,
    server: Value,
    desktop: Value,
    providers: Map<String, Value>,
    keybindings: Value,
    projects: Vec<PortableProject>,
}

const SNAPSHOT_VERSION: u32 = 2;

impl Bundle {
    fn resets_absent(&self, requested: bool) -> bool {
        requested || self.version == SNAPSHOT_VERSION
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PortableProject {
    workspace_root: String,
    attributes: Value,
    settings: Value,
}

struct Policy(Value);

#[derive(Default)]
struct ExcludedFields {
    unknown: BTreeSet<String>,
    ignored: BTreeSet<String>,
}

impl Policy {
    fn new() -> Self {
        Self(
            serde_json::from_str(include_str!("t3-settings-allowlist.json"))
                .expect("valid embedded T3 allowlist"),
        )
    }

    fn rule<'a>(&'a self, rule: &'a Value) -> &'a Value {
        if let Some(name) = rule.as_str() {
            return self.0["definitions"]
                .get(name.strip_prefix('$').expect("allowlist reference"))
                .expect("defined allowlist reference");
        }
        rule
    }

    fn select(
        &self,
        value: &Value,
        rule: &Value,
        path: &str,
        excluded: &mut ExcludedFields,
    ) -> Result<Value> {
        let rule = self.rule(rule);
        if value.is_null() {
            return Ok(Value::Null);
        }
        if rule == &Value::Bool(true) {
            ensure!(
                !value.is_object() && !value.is_array(),
                "Expected a scalar at {path}"
            );
            return Ok(value.clone());
        }
        if let Some(rules) = rule.as_array() {
            let values = value
                .as_array()
                .with_context(|| format!("Expected an array at {path}"))?;
            return Ok(Value::Array(
                values
                    .iter()
                    .enumerate()
                    .map(|(index, value)| {
                        self.select(value, &rules[0], &format!("{path}[{index}]"), excluded)
                    })
                    .collect::<Result<_>>()?,
            ));
        }
        let rules = rule
            .as_object()
            .context("Invalid embedded allowlist rule")?;
        let values = value
            .as_object()
            .with_context(|| format!("Expected an object at {path}"))?;
        let mut selected = Map::new();
        for (key, value) in values {
            let path = format!("{path}.{key}");
            match rules.get(key).or_else(|| rules.get("*")) {
                Some(Value::Bool(false)) => {
                    excluded.ignored.insert(path);
                }
                Some(rule) => {
                    selected.insert(key.clone(), self.select(value, rule, &path, excluded)?);
                }
                None => {
                    excluded.unknown.insert(path);
                }
            }
        }
        Ok(Value::Object(selected))
    }

    fn capture(&self, name: &str, value: &Value, path: &str) -> Result<Value> {
        let mut excluded = ExcludedFields::default();
        let selected = self.select(value, &self.0[name], path, &mut excluded)?;
        for field in excluded.unknown {
            eprintln!(
                "warning: Unknown field {field:?}; excluded. Update t3-settings-allowlist.json to allow it or mark it false to ignore it"
            );
        }
        Ok(selected)
    }

    fn capture_entries(&self, name: &str, server: &Value, key: &str) -> Result<Map<String, Value>> {
        let Some(entries) = server.get(key) else {
            return Ok(Map::new());
        };
        entries
            .as_object()
            .with_context(|| format!("Expected an object at server.{key}"))?
            .iter()
            .map(|(id, value)| {
                Ok((
                    id.clone(),
                    self.capture(name, value, &format!("server.{key}.{id}"))?,
                ))
            })
            .collect()
    }

    fn validate(&self, name: &str, value: &Value) -> Result<()> {
        ensure!(
            if name == "keybindings" {
                value.is_array()
            } else {
                value.is_object()
            },
            "Invalid {name} section shape"
        );
        let mut excluded = ExcludedFields::default();
        self.select(value, &self.0[name], name, &mut excluded)?;
        excluded.unknown.append(&mut excluded.ignored);
        let fields = excluded.unknown;
        ensure!(
            fields.is_empty(),
            "Bundle contains excluded fields: {fields:?}"
        );
        Ok(())
    }

    // Deletion is opt-in: an absent managed key normally means the bundle has no
    // opinion, so a value pruned under another T3 build stays. Unknown object
    // fields survive; lists are replaced as complete values.
    fn merge(
        &self,
        current: &mut Value,
        saved: Option<&Value>,
        rule: &Value,
        remove_absent: bool,
        left_absent: &mut bool,
    ) -> bool {
        if saved.is_none() && !remove_absent {
            return true;
        }
        let rule = self.rule(rule);
        if rule.is_object() && !current.is_object() && saved.is_some_and(Value::is_object) {
            *current = object();
        }
        if rule.is_object() && current.is_object() && saved.is_none_or(Value::is_object) {
            let rules = rule.as_object().unwrap();
            let empty = Map::new();
            let saved = saved.and_then(Value::as_object).unwrap_or(&empty);
            let current = current.as_object_mut().unwrap();
            let keys: BTreeSet<_> = current.keys().chain(saved.keys()).cloned().collect();
            for key in keys {
                if let Some(rule) = rules.get(&key).or_else(|| rules.get("*")) {
                    if rule == &Value::Bool(false) {
                        continue;
                    }
                    if !saved.contains_key(&key) && !remove_absent {
                        *left_absent = true;
                        continue;
                    }
                    let value = current.entry(key.clone()).or_insert(Value::Null);
                    if !self.merge(value, saved.get(&key), rule, remove_absent, left_absent) {
                        current.remove(&key);
                    }
                }
            }
            return !current.is_empty() || !saved.is_empty();
        }
        if let Some(saved) = saved {
            *current = saved.clone();
            return true;
        }
        false
    }

    #[cfg(test)]
    fn merge_section(&self, name: &str, current: &mut Value, saved: &Value) {
        self.merge_section_with(name, current, saved, false);
    }

    fn merge_section_with(
        &self,
        name: &str,
        current: &mut Value,
        saved: &Value,
        remove_absent: bool,
    ) -> bool {
        // A null provider config clears managed options, keeping local credentials.
        let local_config = if name == "provider" && saved.get("config").is_some_and(Value::is_null)
        {
            current.get_mut("config").map(Value::take)
        } else {
            None
        };
        let mut left_absent = false;
        self.merge(
            current,
            Some(saved),
            &self.0[name],
            remove_absent,
            &mut left_absent,
        );
        if let Some(mut config) = local_config
            && self.merge(
                &mut config,
                None,
                &self.0["provider"]["config"],
                true,
                &mut left_absent,
            )
        {
            current["config"] = config;
        }
        left_absent
    }
}

fn object() -> Value {
    json!({})
}

fn portable_path(path: &str, home: &Path) -> String {
    match Path::new(path).strip_prefix(home) {
        Ok(relative) => format!("~/{}", relative.display()),
        Err(_) => path.to_owned(),
    }
}

fn expand_path(path: &str, home: &Path) -> PathBuf {
    path.strip_prefix("~/")
        .map_or_else(|| PathBuf::from(path), |p| home.join(p))
}

fn map_paths(value: &mut Value, home: &Path, capture: bool) {
    match value {
        Value::Object(values) => {
            for (key, value) in values {
                if matches!(
                    key.as_str(),
                    "binaryPath"
                        | "homePath"
                        | "shadowHomePath"
                        | "faviconPath"
                        | "addProjectBaseDirectory"
                ) {
                    if let Some(path) = value.as_str() {
                        *value = Value::String(if capture {
                            portable_path(path, home)
                        } else {
                            expand_path(path, home).to_string_lossy().into_owned()
                        });
                    }
                } else {
                    map_paths(value, home, capture);
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                map_paths(value, home, capture);
            }
        }
        _ => (),
    }
}

fn validate_provider(saved: &Value, local: Option<&Value>) -> Result<()> {
    let driver = saved
        .get("driver")
        .and_then(Value::as_str)
        .context("Provider requires a driver")?;
    if let Some(local) = local.and_then(|v| v.get("driver")).and_then(Value::as_str) {
        ensure!(
            driver == local,
            "A saved provider ID has a different local driver; resolve it before applying"
        );
    }
    if let Some(endpoint) = saved
        .pointer("/config/serverUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let url =
            url::Url::parse(endpoint).map_err(|_| anyhow::anyhow!("Invalid provider serverUrl"))?;
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Provider serverUrl contains credentials or query/fragment data; keep it device-local"
        );
    }
    Ok(())
}

struct SettingsFile {
    path: PathBuf,
    original: Option<Vec<u8>>,
    value: Value,
}

impl SettingsFile {
    fn read(path: PathBuf, default: Value) -> Result<Self> {
        let path = if path.is_symlink() {
            fs::canonicalize(&path).with_context(|| format!("Resolving {}", path.display()))?
        } else {
            path
        };
        let original = match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("Reading {}", path.display())),
        };
        let value = match &original {
            Some(bytes) => serde_json::from_slice(bytes)
                .with_context(|| format!("Parsing {}", path.display()))?,
            None => default,
        };
        Ok(Self {
            path,
            original,
            value,
        })
    }

    fn verify_unchanged(&self) -> Result<()> {
        let latest = match fs::read(&self.path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        ensure!(
            latest == self.original,
            "{} changed during restore; retry after closing the settings editor",
            self.path.display()
        );
        Ok(())
    }

    fn write(self) -> Result<bool> {
        if let Some(bytes) = &self.original
            && serde_json::from_slice::<Value>(bytes)? == self.value
        {
            return Ok(false);
        }
        self.verify_unchanged()?;
        fs::create_dir_all(self.path.parent().context("Settings path needs a parent")?)?;
        util::atomic_write(&self.path, &json_bytes(&self.value)?)?;
        Ok(true)
    }
}

/// Hex owns the dictation dictionary; T3's own bundle leaves
/// `speechCustomWords` out. Each Hex term keeps its sounds-like spellings and
/// the phrases Hex replaces with it as aliases, within T3's limits: 100
/// entries, 8 aliases, 1-50 characters, and no spelling used twice.
fn hex_dictionary(hex: &Value) -> Result<Value> {
    fn add<'a>(entries: &mut Vec<(&'a str, Vec<&'a str>)>, term: &'a str, aliases: Vec<&'a str>) {
        let same = |known: &&str| known.trim().to_lowercase() == term.trim().to_lowercase();
        if let Some(entry) = entries.iter_mut().find(|(known, _)| same(known)) {
            entry.1.extend(aliases);
        } else {
            entries.push((term, aliases));
        }
    }
    let mut entries = Vec::new();
    for word in hex["vocabulary"].as_array().into_iter().flatten() {
        if let Some(term) = word.as_str() {
            add(&mut entries, term, Vec::new());
            continue;
        }
        let term = word["term"]
            .as_str()
            .context("Hex vocabulary entry needs a term")?;
        let aliases = word["sounds_like"].as_array().into_iter().flatten();
        add(
            &mut entries,
            term,
            aliases.filter_map(Value::as_str).collect(),
        );
    }
    let replacements = hex.pointer("/dictation_processing/default_mode/replacements");
    for replacement in replacements.and_then(Value::as_array).into_iter().flatten() {
        let (Some(output), Some(phrase)) = (
            replacement["output"].as_str(),
            replacement["matched_phrase"].as_str(),
        ) else {
            bail!("Hex replacement needs matched_phrase and output strings");
        };
        add(&mut entries, output, vec![phrase]);
    }
    // T3 measures JavaScript string length, which counts UTF-16 units.
    let fits = |spelling: &str| (1..=50).contains(&spelling.trim().encode_utf16().count());
    let mut seen = BTreeSet::new();
    let mut words = Vec::new();
    for (term, aliases) in entries {
        if words.len() == 100 {
            eprintln!(
                "warning: T3 keeps 100 dictionary terms; leaving out {term:?} and later Hex terms"
            );
            break;
        }
        if !fits(term) || !seen.insert(term.trim().to_lowercase()) {
            eprintln!("warning: leaving Hex term {term:?} out of T3: too long or already listed");
            continue;
        }
        let mut kept = Vec::new();
        for alias in aliases {
            if kept.len() < 8 && fits(alias) && seen.insert(alias.trim().to_lowercase()) {
                kept.push(alias);
            } else if !seen.contains(&alias.trim().to_lowercase()) {
                eprintln!(
                    "warning: leaving alias {alias:?} of {term:?} out of T3: T3 takes 8 aliases of up to 50 characters"
                );
            }
        }
        words.push(json!({"term": term, "aliases": kept}));
    }
    Ok(Value::Array(words))
}

/// Copies Hex's dictionary into T3 after every apply and sync, since the sync
/// decision never looks at this field. A Hex problem only warns: the T3
/// settings themselves already landed, and the chezmoi hook must go on to
/// sync Hex.
fn copy_hex_dictionary(home: &Path, base_dir: &Path, dry_run: bool) {
    if let Err(error) = apply_hex_dictionary(home, base_dir, dry_run) {
        eprintln!("warning: left T3's dictation dictionary unchanged: {error:#}");
    }
}

fn apply_hex_dictionary(home: &Path, base_dir: &Path, dry_run: bool) -> Result<()> {
    let path = home.join(".config/hex/portable-settings.json");
    let hex: Value = match fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("Parsing {}", path.display()))?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("Reading {}", path.display())),
    };
    let dir = base_dir.join("userdata");
    if !dir.try_exists()? {
        return Ok(());
    }
    let words = hex_dictionary(&hex)?;
    let mut client = SettingsFile::read(dir.join("client-settings.json"), object())?;
    if client.value.get("speechCustomWords") == Some(&words) {
        return Ok(());
    }
    let count = words.as_array().map_or(0, Vec::len);
    if dry_run {
        println!("t3-settings: would copy {count} Hex dictionary terms into T3 (dry run)");
        return Ok(());
    }
    client
        .value
        .as_object_mut()
        .context("T3 client settings must be an object")?
        .insert("speechCustomWords".to_owned(), words);
    client.write()?;
    println!("t3-settings: copied {count} Hex dictionary terms into T3");
    Ok(())
}

fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

// Like T3's own project CLI, use a short-lived scoped local session and revoke it.
pub(crate) struct Session {
    base_dir: PathBuf,
    cli: PathBuf,
    origin: String,
    id: String,
    authorization: String,
    agent: ureq::Agent,
}

/// Prefer the running server's own runtime CLI over a possibly stale launcher.
fn runtime_cli(runtime: &Value, base_dir: &Path) -> Option<PathBuf> {
    runtime["serverVersion"]
        .as_str()
        .map(|version| base_dir.join("runtime/versions").join(version).join("t3"))
        .filter(|path| path.is_file())
}

fn server_cli(runtime: &Value, home: &Path, base_dir: &Path) -> PathBuf {
    runtime_cli(runtime, base_dir).unwrap_or_else(|| home.join(".local/bin/t3"))
}

fn cli(program: &Path, base_dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let result = Command::new(program)
        .args(args)
        .arg("--base-dir")
        .arg(base_dir)
        .output()
        .context("Starting t3; bootstrap the native CLI first")?;
    ensure!(
        result.status.success(),
        "T3 authentication command failed ({})",
        result.status
    );
    Ok(result.stdout)
}

/// The version directory behind ~/.local/bin/t3, when it links into T3's runtime store.
fn native_cli_version(home: &Path, base_dir: &Path) -> Result<Option<String>> {
    let program = home.join(".local/bin/t3");
    let path = match fs::canonicalize(&program) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("resolve {}", program.display())),
    };
    let root = match fs::canonicalize(base_dir.join("runtime/versions")) {
        Ok(root) => root,
        Err(_) => return Ok(None),
    };
    Ok(path
        .strip_prefix(&root)
        .ok()
        .and_then(|relative| relative.components().next())
        .map(|version| version.as_os_str().to_string_lossy().into_owned()))
}

/// Ask a CLI outside T3's runtime store for the version it reports.
fn reported_cli_version(program: &Path) -> Option<String> {
    reported_cli_version_within(program, Duration::from_secs(5))
}

fn reported_cli_version_within(program: &Path, timeout: Duration) -> Option<String> {
    use std::os::unix::process::CommandExt;

    let mut child = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = send.send(line);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                kill_group(&mut child);
                return None;
            }
        }
    }
    let line = match receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(line) => line,
        Err(_) => {
            kill_group(&mut child);
            return None;
        }
    };
    line.trim().strip_prefix("t3 v").map(str::to_owned)
}

fn kill_group(child: &mut std::process::Child) {
    let _ = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.wait();
}

/// A CLI from another T3 build would migrate the server's database, so refuse it.
/// One whose version cannot be determined is reported but allowed, since it may
/// be a wrapper.
fn ensure_cli_matches_server(runtime: &Value, home: &Path, base_dir: &Path) -> Result<()> {
    let link = home.join(".local/bin/t3");
    // The server's own runtime CLI cannot be older than the server.
    if server_cli(runtime, home, base_dir) != link {
        return Ok(());
    }
    let Some(server_version) = runtime["serverVersion"].as_str() else {
        eprintln!("t3-settings: T3 runtime has no server version; skipping the CLI version check");
        return Ok(());
    };
    let Some(cli_version) =
        native_cli_version(home, base_dir)?.or_else(|| reported_cli_version(&link))
    else {
        if link.exists() {
            eprintln!(
                "t3-settings: could not verify the T3 CLI at {} against server {server_version}; continuing",
                link.display()
            );
        }
        return Ok(());
    };
    ensure!(
        cli_version == server_version,
        "T3 CLI/server version mismatch: {} runs {cli_version}, but the server runs {server_version}; point it at {} or update T3",
        link.display(),
        base_dir
            .join("runtime/versions")
            .join(server_version)
            .join("t3")
            .display(),
    );
    Ok(())
}

/// Whether the runtime record names a process that is still alive.
///
/// T3 does not remove the file when it stops, so an old record can describe a
/// server that is gone.
fn runtime_is_live(runtime: &Value) -> bool {
    let Some(pid) = runtime["pid"].as_i64() else {
        return true;
    };
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    pid > 0
        && (unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// The running server's own CLI, or None when no T3 server runs.
pub(crate) fn running_cli(base_dir: &Path) -> Result<Option<PathBuf>> {
    Ok(
        read_server_runtime(&base_dir.join("userdata/server-runtime.json"))?
            .filter(runtime_is_live)
            .and_then(|runtime| runtime_cli(&runtime, base_dir)),
    )
}

fn read_server_runtime(path: &Path) -> Result<Option<Value>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).context("Parsing T3 server runtime")?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("Reading T3 server runtime"),
    }
}

/// Wait for the running server to publish its endpoint and version.
pub(crate) fn server_runtime(base_dir: &Path) -> Result<Value> {
    let path = base_dir.join("userdata/server-runtime.json");
    util::wait_for_file(&path, std::time::Duration::from_secs(60), || {
        read_server_runtime(&path)
    })
}

/// Whether T3's published runtime names a live server process.
fn server_is_running(base_dir: &Path) -> Result<bool> {
    let runtime = read_server_runtime(&base_dir.join("userdata/server-runtime.json"))?;
    Ok(runtime.as_ref().is_some_and(runtime_is_live))
}

/// Report and skip a best-effort operation when no live T3 server is available.
fn skip_when_stopped(if_running: bool, base_dir: &Path, action: &str) -> Result<bool> {
    if !if_running || server_is_running(base_dir)? {
        return Ok(false);
    }
    eprintln!("t3-settings: T3 is not running; skipping {action}");
    Ok(true)
}

pub(crate) fn resolve_base_dir(home: &Path, base_dir: Option<PathBuf>) -> PathBuf {
    base_dir
        .or_else(|| std::env::var_os("T3CODE_HOME").map(PathBuf::from))
        .unwrap_or_else(|| home.join(".t3"))
}

impl Session {
    fn open(home: &Path, base_dir: &Path, write: bool) -> Result<Self> {
        let runtime = server_runtime(base_dir)?;
        ensure_cli_matches_server(&runtime, home, base_dir)?;
        Self::issue(
            &runtime,
            base_dir,
            server_cli(&runtime, home, base_dir),
            "dotfiles-settings",
            write,
        )
    }

    /// A read-only session with the running server, or None when T3 is stopped.
    pub(crate) fn open_for_cleanup(base_dir: &Path) -> Result<Option<Self>> {
        let Some(runtime) = read_server_runtime(&base_dir.join("userdata/server-runtime.json"))?
            .filter(runtime_is_live)
        else {
            return Ok(None);
        };
        let cli = runtime_cli(&runtime, base_dir).context("Missing running T3 server's CLI")?;
        Self::issue(&runtime, base_dir, cli, "sweep", false).map(Some)
    }

    fn issue(
        runtime: &Value,
        base_dir: &Path,
        cli_path: PathBuf,
        label: &str,
        write: bool,
    ) -> Result<Self> {
        let origin = runtime["origin"]
            .as_str()
            .context("Start the T3 background server before capturing or restoring projects")?
            .to_owned();
        let url = url::Url::parse(&origin).context("Invalid T3 runtime origin")?;
        ensure!(
            url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
            "T3 runtime must expose a local HTTP endpoint"
        );
        let mut args = vec![
            "auth",
            "session",
            "issue",
            "--json",
            "--ttl",
            "5m",
            "--label",
            label,
            "--scope",
            "orchestration:read",
        ];
        if write {
            args.extend(["--scope", "orchestration:operate"]);
        }
        let issued: Value = serde_json::from_slice(&cli(&cli_path, base_dir, &args)?)
            .context("Parsing scoped T3 session")?;
        Ok(Self {
            base_dir: base_dir.to_owned(),
            cli: cli_path,
            origin,
            id: issued["sessionId"]
                .as_str()
                .context("Missing session ID")?
                .to_owned(),
            authorization: format!(
                "Bearer {}",
                issued["token"].as_str().context("Missing session token")?
            ),
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(15)))
                .http_status_as_error(false)
                .max_redirects(0)
                .proxy(None)
                .build()
                .into(),
        })
    }

    pub(crate) fn shell(&self, timeout: Duration) -> Result<Value> {
        let mut response = self
            .agent
            .get(format!("{}/api/orchestration/shell", self.origin))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("authorization", &self.authorization)
            .header("x-t3-orchestration-protocol", "2")
            .call()
            .context("Read T3 orchestration shell")?;
        ensure!(
            response.status().is_success(),
            "T3 orchestration shell returned HTTP {}",
            response.status()
        );
        response
            .body_mut()
            .read_json()
            .context("Parse T3 orchestration shell")
    }

    fn request(&self, body: Option<&Value>) -> Result<Value> {
        let mut response = match body {
            Some(body) => self
                .agent
                .post(format!("{}/api/projects/mutate", self.origin))
                .header("authorization", &self.authorization)
                .send_json(body)?,
            None => self
                .agent
                .get(format!("{}/api/projects", self.origin))
                .header("authorization", &self.authorization)
                .call()?,
        };
        ensure!(
            response.status().is_success(),
            "T3 project API returned HTTP {}",
            response.status()
        );
        response
            .body_mut()
            .read_json()
            .context("Parsing T3 project API response")
    }

    fn projects(&self) -> Result<Vec<Value>> {
        match self.request(None)?["projects"].take() {
            Value::Array(projects) => Ok(projects),
            _ => anyhow::bail!("Project snapshot is missing its projects array"),
        }
    }

    fn mutate(&self, action: &str, id: &str, mut attributes: Value) -> Result<Value> {
        let body = attributes
            .as_object_mut()
            .context("Project attributes must be an object")?;
        body.insert("type".into(), json!(action));
        body.insert("projectId".into(), json!(id));
        body.insert("commandId".into(), json!(uuid()?));
        self.request(Some(&attributes))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Err(error) = cli(
            &self.cli,
            &self.base_dir,
            &["auth", "session", "revoke", &self.id],
        ) {
            eprintln!(
                "Could not revoke the short-lived T3 session; it expires in five minutes: {error}"
            );
        }
    }
}

fn uuid() -> Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/uuid")
        .context("Generating a Linux project/command UUID")?
        .trim()
        .to_owned())
}

fn warn_live_unknown_fields(
    policy: &Policy,
    client: &Value,
    server: &Value,
    desktop: &Value,
    keybindings: &Value,
) -> Result<()> {
    for (name, value) in [
        ("client", client),
        ("server", server),
        ("desktop", desktop),
        ("keybindings", keybindings),
    ] {
        policy.capture(name, value, name)?;
    }
    for (key, name) in [
        ("providerInstances", "provider"),
        ("projectSettingsOverrides", "projectSettings"),
    ] {
        policy.capture_entries(name, server, key)?;
    }
    Ok(())
}

/// Managed client and server keys, as `section.key`, that the installed T3
/// build never references. T3 stops writing a retired setting, but older
/// bundles and hosts still carry it; dropping it here lets capture remove it
/// from the bundle and apply remove it from live files instead of keeping it
/// alive forever. Without an installed runtime nothing counts as retired.
fn retired_fields(policy: &Policy, base_dir: &Path) -> Result<BTreeSet<String>> {
    let Some(version) = read_server_runtime(&base_dir.join("userdata/server-runtime.json"))?
        .and_then(|runtime| runtime["serverVersion"].as_str().map(str::to_owned))
    else {
        return Ok(BTreeSet::new());
    };
    let root = base_dir.join("runtime/versions").join(&version);
    let mut sources = vec![root.join("t3")];
    if let Ok(entries) = fs::read_dir(root.join("client/assets")) {
        sources.extend(
            entries
                .filter_map(|entry| Some(entry.ok()?.path()))
                .filter(|path| path.extension().is_some_and(|ext| ext == "js")),
        );
    }
    if !sources[0].is_file() || sources.len() == 1 {
        eprintln!(
            "warning: T3 {version} runtime code is missing under {}; cannot detect retired settings",
            root.display()
        );
        return Ok(BTreeSet::new());
    }
    let mut managed = BTreeSet::new();
    for section in ["client", "server"] {
        for (key, rule) in policy.0[section].as_object().into_iter().flatten() {
            if key != "*" && rule != &Value::Bool(false) {
                managed.insert(key.as_str());
            }
        }
    }
    let pattern = managed
        .iter()
        .map(|key| regex::escape(key))
        .collect::<Vec<_>>()
        .join("|");
    let pattern = regex::bytes::Regex::new(&format!(r"(?-u)\b(?:{pattern})\b"))?;
    let mut referenced = BTreeSet::new();
    for source in &sources {
        let code = fs::read(source).with_context(|| format!("Reading {}", source.display()))?;
        for found in pattern.find_iter(&code) {
            referenced.insert(found.as_bytes().to_vec());
        }
    }
    let mut retired = BTreeSet::new();
    for section in ["client", "server"] {
        for (key, rule) in policy.0[section].as_object().into_iter().flatten() {
            if key != "*" && rule != &Value::Bool(false) && !referenced.contains(key.as_bytes()) {
                eprintln!(
                    "warning: T3 {version} no longer uses \"{section}.{key}\"; dropped from sync. Remove it from t3-settings-allowlist.json"
                );
                retired.insert(format!("{section}.{key}"));
            }
        }
    }
    Ok(retired)
}

fn drop_retired(retired: &BTreeSet<String>, client: &mut Value, server: &mut Value) {
    for (section, value) in [("client", client), ("server", server)] {
        if let Some(values) = value.as_object_mut() {
            values.retain(|key, _| !retired.contains(&format!("{section}.{key}")));
        }
    }
}

// Legacy v1 comparison only. V2 snapshots retain every persisted value, and
// reset absent managed keys on apply instead of guessing another build's defaults.
fn prune_defaults(value: &mut Value, defaults: &Value) {
    let (Some(values), Some(defaults)) = (value.as_object_mut(), defaults.as_object()) else {
        return;
    };
    values.retain(|key, value| {
        let Some(default) = defaults.get(key) else {
            return true;
        };
        if value == default {
            return false;
        }
        prune_defaults(value, default);
        !value.as_object().is_some_and(Map::is_empty)
    });
}

fn normalize_bundle_value(value: &mut Value, defaults: &crate::t3_defaults::Defaults) {
    if value["version"] == SNAPSHOT_VERSION {
        return;
    }
    if let Some(client) = value.get_mut("client") {
        prune_defaults(client, &defaults.client);
    }
    if let Some(server) = value.get_mut("server") {
        prune_defaults(server, &defaults.server);
    }
}

fn capture(
    policy: &Policy,
    home: &Path,
    base_dir: &Path,
    defaults: Option<&Defaults>,
    version: u32,
) -> Result<Bundle> {
    let dir = base_dir.join("userdata");
    let mut client = policy.capture(
        "client",
        &SettingsFile::read(dir.join("client-settings.json"), object())?.value,
        "client",
    )?;
    let raw_server = SettingsFile::read(dir.join("settings.json"), object())?.value;
    let mut server = policy.capture("server", &raw_server, "server")?;
    let desktop = policy.capture(
        "desktop",
        &SettingsFile::read(dir.join("desktop-settings.json"), object())?.value,
        "desktop",
    )?;
    let keybindings = policy.capture(
        "keybindings",
        &SettingsFile::read(dir.join("keybindings.json"), json!([]))?.value,
        "keybindings",
    )?;
    drop_retired(&retired_fields(policy, base_dir)?, &mut client, &mut server);
    if version == 1
        && let Some(defaults) = defaults
    {
        prune_defaults(&mut client, &defaults.client);
        prune_defaults(&mut server, &defaults.server);
    }
    let providers = policy.capture_entries("provider", &raw_server, "providerInstances")?;
    for provider in providers.values() {
        validate_provider(provider, None)?;
    }
    let mut overrides =
        policy.capture_entries("projectSettings", &raw_server, "projectSettingsOverrides")?;
    let session = Session::open(home, base_dir, false)?;
    let mut projects = Vec::new();
    for project in session.projects()? {
        if !project["deletedAt"].is_null() {
            continue;
        }
        let root = project["workspaceRoot"]
            .as_str()
            .context("Project requires a workspace root")?;
        if Path::new(root) == base_dir.join("scratch") {
            continue;
        }
        let id = project["id"].as_str().context("Project requires an ID")?;
        projects.push(PortableProject {
            workspace_root: portable_path(root, home),
            attributes: policy.capture("project", &project, &format!("projects.{id}"))?,
            settings: overrides.remove(id).unwrap_or_else(object),
        });
    }
    projects.sort_by(|a, b| a.workspace_root.cmp(&b.workspace_root));
    let mut bundle = Bundle {
        version,
        client,
        server,
        desktop,
        providers,
        keybindings,
        projects,
    };
    transform_paths(&mut bundle, home, true);
    Ok(bundle)
}

/// Carries over bundle projects whose checkout is absent on this host, so a
/// capture here does not drop projects that only exist on another machine.
/// Removing such a project from the shared bundle is a manual edit.
/// The projects sync treats as this host's view of projects checked out only
/// elsewhere: those of the last synced bundle. Taking them from the incoming
/// bundle would make another host's project edit look like a local one and
/// turn every such update into a conflict.
fn synced_projects(load: &StateLoad, incoming: &Bundle) -> Vec<PortableProject> {
    let StateLoad::Present(state) = load else {
        return incoming.projects.clone();
    };
    serde_json::from_value(state.bundle["projects"].clone()).unwrap_or_else(|error| {
        eprintln!(
            "warning: sync state has unreadable projects ({error}); comparing against the incoming bundle's"
        );
        incoming.projects.clone()
    })
}

fn keep_absent_projects(live: &mut Bundle, shared: &[PortableProject], home: &Path) {
    let before = live.projects.len();
    for project in shared {
        if !expand_path(&project.workspace_root, home).is_dir()
            && !live.projects[..before]
                .iter()
                .any(|own| own.workspace_root == project.workspace_root)
        {
            live.projects.push(project.clone());
        }
    }
    live.projects
        .sort_by(|a, b| a.workspace_root.cmp(&b.workspace_root));
}

fn transform_paths(bundle: &mut Bundle, home: &Path, capture: bool) {
    map_paths(&mut bundle.server, home, capture);
    for provider in bundle.providers.values_mut() {
        map_paths(provider, home, capture);
    }
    for project in &mut bundle.projects {
        map_paths(&mut project.attributes, home, capture);
    }
}

fn validate_bundle(policy: &Policy, bundle: &Bundle) -> Result<()> {
    ensure!(
        matches!(bundle.version, 1 | SNAPSHOT_VERSION),
        "Unsupported portable T3 bundle version"
    );
    for (name, value) in [
        ("client", &bundle.client),
        ("server", &bundle.server),
        ("desktop", &bundle.desktop),
        ("keybindings", &bundle.keybindings),
    ] {
        policy.validate(name, value)?;
    }
    for provider in bundle.providers.values() {
        policy.validate("provider", provider)?;
        validate_provider(provider, None)?;
    }
    for binding in bundle
        .keybindings
        .as_array()
        .context("Keybindings must be an array")?
    {
        ensure!(
            binding.get("key").and_then(Value::as_str).is_some()
                && binding.get("command").and_then(Value::as_str).is_some(),
            "Keybinding requires key and command strings"
        );
    }
    let mut roots = BTreeSet::new();
    for project in &bundle.projects {
        ensure!(
            roots.insert(&project.workspace_root),
            "Duplicate project workspace in portable bundle"
        );
        ensure!(
            project.attributes["title"]
                .as_str()
                .is_some_and(|t| !t.trim().is_empty()),
            "Project requires a title"
        );
        for (name, value) in [
            ("project", &project.attributes),
            ("projectSettings", &project.settings),
        ] {
            policy.validate(name, value)?;
        }
    }
    Ok(())
}

fn restore_projects<'a>(
    session: &Session,
    bundle: &'a Bundle,
    home: &Path,
    dry_run: bool,
) -> Result<Vec<(String, &'a PortableProject)>> {
    let mut local = BTreeMap::new();
    for project in session.projects()? {
        if !project["deletedAt"].is_null() {
            continue;
        }
        let root = PathBuf::from(
            project["workspaceRoot"]
                .as_str()
                .context("Project requires a workspace root")?,
        );
        ensure!(
            local.insert(root, project).is_none(),
            "Multiple active projects share a workspace root"
        );
    }
    let mut ids = Vec::new();
    for project in &bundle.projects {
        let root = expand_path(&project.workspace_root, home);
        ensure!(
            root.is_absolute(),
            "Project workspace must be absolute or start with ~/"
        );
        if !root.is_dir() {
            eprintln!(
                "Skipping {}: checkout is missing; clone it and apply again",
                root.display()
            );
            continue;
        }
        let current = match local.entry(root.clone()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(_) if dry_run => {
                println!("Would register {}", root.display());
                continue;
            }
            Entry::Vacant(entry) => {
                let id = uuid()?;
                let created = session.mutate(
                    "project.create",
                    &id,
                    json!({
                        "title": project.attributes["title"],
                        "workspaceRoot": root,
                        "createWorkspaceRootIfMissing": false,
                    }),
                )?;
                println!("Registered {}", root.display());
                entry.insert(created)
            }
        };
        let id = current["id"]
            .as_str()
            .context("Project requires an ID")?
            .to_owned();
        if !dry_run
            && project
                .attributes
                .as_object()
                .unwrap()
                .iter()
                .any(|(key, value)| current.get(key) != Some(value))
        {
            session.mutate("project.update", &id, project.attributes.clone())?;
        }
        ids.push((id, project));
    }
    Ok(ids)
}

fn settings_map<'a>(server: &'a mut Value, key: &str) -> Result<&'a mut Map<String, Value>> {
    server
        .as_object_mut()
        .context("Local server settings must be an object")?
        .entry(key.to_owned())
        .or_insert_with(object)
        .as_object_mut()
        .with_context(|| format!("Local {key} must be an object"))
}

fn restore_server(
    policy: &Policy,
    server: &mut Value,
    bundle: &Bundle,
    projects: &[(String, &PortableProject)],
    remove_absent: bool,
) -> Result<bool> {
    ensure!(
        server.is_object(),
        "Local server settings must be an object"
    );
    let mut left_absent =
        policy.merge_section_with("server", server, &bundle.server, remove_absent);
    if !bundle.providers.is_empty() {
        let local = settings_map(server, "providerInstances")?;
        for (id, saved) in &bundle.providers {
            validate_provider(saved, local.get(id))?;
            left_absent |= policy.merge_section_with(
                "provider",
                local.entry(id.clone()).or_insert_with(object),
                saved,
                remove_absent,
            );
        }
    }
    for (id, project) in projects {
        let overrides = settings_map(server, "projectSettingsOverrides")?;
        left_absent |= policy.merge_section_with(
            "projectSettings",
            overrides.entry(id.clone()).or_insert_with(object),
            &project.settings,
            remove_absent,
        );
    }
    Ok(left_absent)
}

/// Apply the packaged tool filter only to OpenCode instances T3 launches.
pub(crate) fn configure_owned_opencode(base_dir: &Path, config_path: &Path) -> Result<()> {
    let variable = json!({"name": "OPENCODE_CONFIG", "value": config_path, "sensitive": false});
    let mut server = SettingsFile::read(base_dir.join("userdata/settings.json"), object())?;
    let legacy_opencode = server.value["providers"].get("opencode").is_some();
    let providers = settings_map(&mut server.value, "providerInstances")?;

    // T3 supplies this default instance implicitly. Leave legacy settings for T3 to migrate.
    if legacy_opencode && !providers.contains_key("opencode") {
        eprintln!(
            "agent-tools: T3 must migrate its legacy OpenCode settings first; the filter will be applied on a subsequent start"
        );
    } else {
        providers
            .entry("opencode".to_owned())
            .or_insert_with(|| json!({"driver": "opencode"}));
    }

    for (id, provider) in providers {
        if provider["driver"] != "opencode" {
            continue;
        }
        if provider["config"]["serverUrl"]
            .as_str()
            .is_some_and(|url| !url.trim().is_empty())
        {
            if let Some(environment) = provider
                .get_mut("environment")
                .and_then(Value::as_array_mut)
            {
                environment.retain(|entry| entry != &variable);
            }
            continue;
        }
        let environment = provider
            .as_object_mut()
            .context("OpenCode provider must be an object")?
            .entry("environment")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .with_context(|| format!("Environment for T3 provider {id} must be an array"))?;
        if environment
            .iter()
            .any(|entry| entry["name"] == "OPENCODE_CONFIG" && entry != &variable)
        {
            eprintln!(
                "agent-tools: leaving T3 provider {id} unchanged: it already has a different OPENCODE_CONFIG"
            );
            continue;
        }
        if !environment.contains(&variable) {
            environment.push(variable.clone());
        }
    }
    if server.write()? {
        eprintln!("agent-tools: updated T3's OpenCode provider configuration");
    }
    Ok(())
}

fn configure_native_opencode(server: &mut Value, home: &Path) -> Result<()> {
    let Some(providers) = server
        .get_mut("providerInstances")
        .and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    let mut password = None;
    for provider in providers.values_mut() {
        if provider["driver"] != "opencode" || provider["enabled"] != true {
            continue;
        }
        let Some(server_url) = provider["config"]["serverUrl"].as_str() else {
            continue;
        };
        let url = url::Url::parse(server_url)?;
        if url.scheme() != "http"
            || !matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            || url.path() != "/"
            || url.port_or_known_default() != Some(14096)
        {
            continue;
        }
        let password = match password {
            Some(ref password) => password,
            None => password.insert(crate::opencode::wait_password(
                &home.join(".config/opencode/service.json"),
            )?),
        };
        provider["config"]
            .as_object_mut()
            .context("OpenCode config requires an object")?
            .insert("serverPassword".into(), json!(password));
    }
    Ok(())
}

/// Lenient twin of the `configure_native_opencode` match: a background
/// reconciliation must skip odd providers, never fail the whole sync on them.
fn uses_native_opencode(provider: &Value) -> bool {
    if provider["driver"] != "opencode" || provider["enabled"] != true {
        return false;
    }
    let Some(server_url) = provider["config"]["serverUrl"].as_str() else {
        return false;
    };
    let Ok(url) = url::Url::parse(server_url) else {
        return false;
    };
    url.scheme() == "http"
        && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
        && url.path() == "/"
        && url.port_or_known_default() == Some(14096)
}

/// Read-only check for `ensure_native_password`, also used to preview the
/// refresh on dry runs that otherwise report no action.
fn native_password_stale(home: &Path, base_dir: &Path) -> Result<bool> {
    let server = SettingsFile::read(base_dir.join("userdata/settings.json"), object())?;
    let Some(password) = crate::opencode::password(&home.join(".config/opencode/service.json"))?
    else {
        return Ok(false);
    };
    Ok(server
        .value
        .get("providerInstances")
        .and_then(Value::as_object)
        .is_some_and(|providers| {
            providers
                .values()
                .filter(|p| uses_native_opencode(p))
                .any(|p| {
                    p["config"].get("serverPassword").and_then(Value::as_str) != Some(&password)
                })
        }))
}

/// Re-inject the native OpenCode password when only it changed. The password
/// is excluded from sync comparisons, so an otherwise-in-sync run would never
/// notice a rotation. Non-blocking: a missing service file simply skips.
fn ensure_native_password(home: &Path, base_dir: &Path) -> Result<bool> {
    if !native_password_stale(home, base_dir)? {
        return Ok(false);
    }
    let mut server = SettingsFile::read(base_dir.join("userdata/settings.json"), object())?;
    let Some(password) = crate::opencode::password(&home.join(".config/opencode/service.json"))?
    else {
        return Ok(false);
    };
    let Some(providers) = server
        .value
        .get_mut("providerInstances")
        .and_then(Value::as_object_mut)
    else {
        return Ok(false);
    };
    let mut changed = false;
    for provider in providers.values_mut() {
        if !uses_native_opencode(provider) {
            continue;
        }
        let config = provider["config"]
            .as_object_mut()
            .context("OpenCode config requires an object")?;
        if config.get("serverPassword").and_then(Value::as_str) != Some(&password) {
            config.insert("serverPassword".into(), json!(password));
            changed = true;
        }
    }
    if changed {
        server.write()?;
    }
    Ok(changed)
}

const SECTIONS: [&str; 4] = ["client", "desktop", "keybindings", "server"];

/// T3 stores read-aloud settings as one object, but portable captures skip
/// `environmentId` because it names a local environment. The object still
/// requires the key, so fill the schema default after merging instead of
/// writing a file the desktop app cannot decode.
fn merge_client_settings(
    policy: &Policy,
    client: &mut Value,
    saved: &Value,
    remove_absent: bool,
) -> bool {
    let left_absent = policy.merge_section_with("client", client, saved, remove_absent);
    if let Some(read_aloud) = client.get_mut("readAloud").and_then(Value::as_object_mut) {
        read_aloud.entry("environmentId").or_insert(Value::Null);
    }
    left_absent
}

fn apply(
    policy: &Policy,
    mut bundle: Bundle,
    home: &Path,
    base_dir: &Path,
    dry_run: bool,
    record: bool,
    remove_absent: bool,
) -> Result<()> {
    validate_bundle(policy, &bundle)?;
    let remove_absent = bundle.resets_absent(remove_absent);
    transform_paths(&mut bundle, home, false);
    let dir = base_dir.join("userdata");
    let mut client = SettingsFile::read(dir.join("client-settings.json"), object())?;
    let mut desktop = SettingsFile::read(dir.join("desktop-settings.json"), object())?;
    let mut keybindings = SettingsFile::read(dir.join("keybindings.json"), json!([]))?;
    let mut server = SettingsFile::read(dir.join("settings.json"), object())?;
    warn_live_unknown_fields(
        policy,
        &client.value,
        &server.value,
        &desktop.value,
        &keybindings.value,
    )?;
    let retired = retired_fields(policy, base_dir)?;
    let mut left_absent =
        merge_client_settings(policy, &mut client.value, &bundle.client, remove_absent);
    left_absent |= policy.merge_section_with(
        "desktop",
        &mut desktop.value,
        &bundle.desktop,
        remove_absent,
    );
    keybindings.value = bundle.keybindings.clone();
    // Check driver conflicts before project mutations, then recheck the latest settings.
    for (id, provider) in &bundle.providers {
        validate_provider(provider, server.value["providerInstances"].get(id))?;
    }
    let session = Session::open(home, base_dir, !dry_run)?;
    let ids = restore_projects(&session, &bundle, home, dry_run)?;
    server = SettingsFile::read(dir.join("settings.json"), object())?;
    left_absent |= restore_server(policy, &mut server.value, &bundle, &ids, remove_absent)?;
    drop_retired(&retired, &mut client.value, &mut server.value);
    configure_native_opencode(&mut server.value, home)?;
    if left_absent {
        eprintln!(
            "t3-settings: kept live managed settings the bundle does not mention; use t3-settings apply --remove-absent to reset them to T3 defaults"
        );
    }
    if dry_run {
        println!(
            "Validated portable settings and {} existing projects; no settings or projects changed",
            ids.len()
        );
        return Ok(());
    }
    let files = [client, desktop, keybindings, server];
    // Project mutations above take seconds; recheck every file before writing
    // any of them so a concurrent editor cannot cause a partial restore.
    for file in &files {
        file.verify_unchanged()?;
    }
    let snapshots = original_snapshots(&files.iter().collect::<Vec<_>>());
    let mut changed = 0;
    for file in files {
        changed += usize::from(file.write()?);
    }
    if record && changed > 0 {
        let mut before_all = Map::new();
        let mut after_all = Map::new();
        for ((before, after), section) in snapshots.into_iter().zip(SECTIONS) {
            before_all.insert(section.to_owned(), before);
            after_all.insert(section.to_owned(), after);
        }
        let before = Value::Object(before_all);
        let after = Value::Object(after_all);
        record_history(
            home,
            "apply",
            false,
            diff_summary(&before, &after),
            &before,
            &after,
        )?;
    }
    println!(
        "Merged portable settings into {changed} files and restored {} projects. Restart the desktop to reload client preferences",
        ids.len()
    );
    Ok(())
}

fn original_snapshots(files: &[&SettingsFile]) -> Vec<(Value, Value)> {
    files
        .iter()
        .map(|file| {
            let before = file
                .original
                .as_ref()
                .and_then(|bytes| serde_json::from_slice(bytes).ok())
                .unwrap_or(Value::Null);
            (before, file.value.clone())
        })
        .collect()
}

const SYNC_STATE_VERSION: u32 = 1;
const HISTORY_KEEP: usize = 30;
const MAX_DIFF_LINES: usize = 120;
const DIFF_VALUE_LIMIT: usize = 160;

/// Last reconciled content of both sides, used to detect who changed.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SyncState {
    version: u32,
    bundle: Value,
    live: Option<Value>,
}

#[derive(Deserialize, Serialize)]
struct HistoryEntry {
    timestamp: String,
    direction: String,
    forced: bool,
    diff: Vec<String>,
    before: Value,
    after: Value,
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    InSync,
    CaptureLive,
    ApplyBundle,
    Provision,
    /// No sync record yet, but live settings exist and differ from the bundle.
    /// Without a common ancestor this is adoption (fresh-machine onboarding),
    /// not a conflict: the live side is backed up to history, then the bundle
    /// is applied.
    AdoptBundle,
    Conflict,
}

fn decide(load: &StateLoad, live: Option<&Value>, bundle: &Value) -> Decision {
    let Some(live) = live else {
        return Decision::Provision;
    };
    // Agreeing sides are in sync even against a stale record or manual apply.
    if live == bundle {
        return Decision::InSync;
    }
    match load {
        // No common ancestor exists to call this a conflict: the live side
        // is backed up to history, then the bundle is applied.
        StateLoad::Absent => Decision::AdoptBundle,
        // Without a usable record neither side can be proven unchanged, so
        // stop instead of picking a winner.
        StateLoad::Unusable => Decision::Conflict,
        StateLoad::Present(state) => {
            let live_changed = state.live.as_ref() != Some(live);
            let bundle_changed = &state.bundle != bundle;
            match (live_changed, bundle_changed) {
                (false, false) => Decision::InSync,
                (true, false) => Decision::CaptureLive,
                (false, true) => Decision::ApplyBundle,
                // Both sides moved, but if one side's edits already appear in
                // the other (e.g. a newly allowlisted field that every host
                // gains), taking the other side loses nothing.
                (true, true) if carries(state.live.as_ref(), live, bundle) => Decision::ApplyBundle,
                (true, true) if carries(Some(&state.bundle), bundle, live) => Decision::CaptureLive,
                (true, true) => Decision::Conflict,
            }
        }
    }
}

/// Whether every change from `base` to `changed` is also present in `target`.
fn carries(base: Option<&Value>, changed: &Value, target: &Value) -> bool {
    if base == Some(changed) {
        return true;
    }
    match (base, changed, target) {
        (Some(Value::Object(base)), Value::Object(changed), Value::Object(target)) => base
            .keys()
            .chain(changed.keys())
            .all(|key| match (base.get(key), changed.get(key)) {
                (before, after) if before == after => true,
                (_, None) => !target.contains_key(key),
                (before, Some(after)) => target
                    .get(key)
                    .is_some_and(|target| carries(before, after, target)),
            }),
        _ => changed == target,
    }
}

fn sync_state_path(home: &Path) -> PathBuf {
    crate::agent_tools::state_dir(home).join("t3-settings-sync.json")
}

fn history_dir(home: &Path) -> PathBuf {
    crate::agent_tools::state_dir(home).join("t3-settings-history")
}

/// How the last reconciliation record loaded. Only a missing record means
/// fresh-machine onboarding; a corrupt record or one from a newer version
/// must stop like a conflict instead of silently adopting the bundle over
/// live customizations.
enum StateLoad {
    Absent,
    Unusable,
    Present(SyncState),
}

fn load_state(home: &Path) -> StateLoad {
    let path = sync_state_path(home);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return StateLoad::Absent,
        Err(error) => {
            eprintln!(
                "warning: cannot read T3 sync state at {}: {error}",
                path.display()
            );
            return StateLoad::Unusable;
        }
    };
    match serde_json::from_slice::<SyncState>(&bytes) {
        Ok(state) if state.version == SYNC_STATE_VERSION => StateLoad::Present(state),
        Ok(_) => {
            eprintln!("warning: ignoring T3 sync state with an unsupported version");
            StateLoad::Unusable
        }
        Err(error) => {
            eprintln!("warning: ignoring corrupt T3 sync state: {error}");
            StateLoad::Unusable
        }
    }
}

fn save_state(home: &Path, state: &SyncState) -> Result<()> {
    let path = sync_state_path(home);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    util::atomic_write(&path, &json_bytes(state)?)?;
    Ok(())
}

fn record_history(
    home: &Path,
    direction: &str,
    forced: bool,
    diff: Vec<String>,
    before: &Value,
    after: &Value,
) -> Result<()> {
    let dir = history_dir(home);
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let entry = HistoryEntry {
        timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        direction: direction.to_owned(),
        forced,
        diff,
        before: before.clone(),
        after: after.clone(),
    };
    let name = format!(
        "{}-{}.json",
        chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ"),
        direction
    );
    util::atomic_write(&dir.join(&name), &json_bytes(&entry)?)?;
    let mut names: Vec<_> = fs::read_dir(&dir)?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json"))
        .collect();
    names.sort();
    while names.len() > HISTORY_KEEP {
        let _ = fs::remove_file(dir.join(names.remove(0)));
    }
    Ok(())
}

/// Newest history entry, so an unchanged conflict stops re-archiving itself
/// on every trigger and evicting real recovery snapshots from retention.
fn last_history_entry(home: &Path) -> Option<HistoryEntry> {
    let dir = history_dir(home);
    let latest = fs::read_dir(&dir)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json"))
        .max()?;
    serde_json::from_slice(&fs::read(dir.join(latest)).ok()?).ok()
}

fn describe(value: &Value) -> String {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "?".into());
    if text.chars().count() > DIFF_VALUE_LIMIT {
        let truncated: String = text.chars().take(DIFF_VALUE_LIMIT).collect();
        format!("{truncated}…")
    } else {
        text
    }
}

fn diff_values(old: &Value, new: &Value, path: &str, out: &mut Vec<String>) {
    if old == new || out.len() >= MAX_DIFF_LINES {
        return;
    }
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            let mut keys: BTreeSet<&String> = BTreeSet::new();
            keys.extend(old.keys());
            keys.extend(new.keys());
            for key in keys {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match (old.get(key), new.get(key)) {
                    (Some(o), Some(n)) => diff_values(o, n, &child, out),
                    (Some(o), None) => {
                        out.push(format!("{child}: {} → (absent)", describe(o)));
                    }
                    (None, Some(n)) => {
                        out.push(format!("{child}: (absent) → {}", describe(n)));
                    }
                    (None, None) => unreachable!(),
                }
                if out.len() >= MAX_DIFF_LINES {
                    return;
                }
            }
        }
        (Value::Array(old), Value::Array(new)) => {
            if old.len() != new.len() {
                out.push(format!(
                    "{path}: [{} items → {} items]",
                    old.len(),
                    new.len()
                ));
            }
            for (index, (o, n)) in old.iter().zip(new.iter()).enumerate() {
                diff_values(o, n, &format!("{path}[{index}]"), out);
                if out.len() >= MAX_DIFF_LINES {
                    return;
                }
            }
            for (index, item) in new.iter().enumerate().skip(old.len()) {
                out.push(format!("{path}[{index}]: (absent) → {}", describe(item)));
            }
            for (index, item) in old.iter().enumerate().skip(new.len()) {
                out.push(format!("{path}[{index}]: {} → (absent)", describe(item)));
            }
        }
        _ => out.push(format!("{path}: {} → {}", describe(old), describe(new))),
    }
}

fn diff_summary(old: &Value, new: &Value) -> Vec<String> {
    let mut out = Vec::new();
    diff_values(old, new, "", &mut out);
    if out.len() >= MAX_DIFF_LINES {
        out.push(format!("… (truncated at {MAX_DIFF_LINES} lines)"));
    }
    out
}

fn print_diff(diff: &[String]) {
    if diff.is_empty() {
        println!("  (no content changes)");
    }
    for line in diff {
        println!("  {line}");
    }
}

fn read_bundle_file(path: &Path) -> Result<Option<Bundle>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes)
                .with_context(|| format!("Parsing {}", path.display()))?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
    }
}

fn bundle_value(bundle: &Bundle) -> Result<Value> {
    serde_json::to_value(bundle).context("Serializing portable bundle")
}

fn write_bundle_file(path: &Path, base_dir: &Path, bundle: &Bundle) -> Result<bool> {
    let output = capture_destination(path, base_dir)?;
    let bytes = json_bytes(bundle)?;
    match fs::read(&output) {
        Ok(current) if current == bytes => Ok(false),
        Ok(_) | Err(_) => {
            util::atomic_write(&output, &bytes)?;
            Ok(true)
        }
    }
}

/// Where a sync applies and re-reads settings.
struct SyncTarget<'a> {
    policy: &'a Policy,
    home: &'a Path,
    base_dir: &'a Path,
    defaults: Option<&'a Defaults>,
}

struct SyncFlags {
    dry_run: bool,
    force_apply: bool,
    force_capture: bool,
    allow_version_mismatch: bool,
    no_capture: bool,
}

fn sync_apply_and_snapshot(
    target: &SyncTarget,
    bundle: Bundle,
    bundle_val: Value,
    live_val: Option<Value>,
    forced: bool,
    direction: &str,
) -> Result<()> {
    let SyncTarget {
        policy,
        home,
        base_dir,
        defaults,
    } = *target;
    let before = live_val.clone().unwrap_or_else(|| json!({}));
    let bundle_version = bundle.version;
    let shared_projects = bundle.projects.clone();
    apply(policy, bundle, home, base_dir, false, false, false)?;
    // The common operation only needs the post-apply snapshot and the diff
    // against it; a failed re-read falls back to the intended bundle values
    // with unknown live content.
    let live = match capture(policy, home, base_dir, defaults, bundle_version) {
        Ok(mut fresh) => {
            keep_absent_projects(&mut fresh, &shared_projects, home);
            Some(bundle_value(&fresh)?)
        }
        Err(error) => {
            eprintln!("warning: applied the bundle but could not re-read live settings: {error:#}");
            None
        }
    };
    let after = live.as_ref().unwrap_or(&bundle_val);
    let diff = diff_summary(&before, after);
    // A no-op forced sync still refreshes state, but an empty diff is
    // not worth a history slot.
    if !diff.is_empty() {
        print_diff(&diff);
        record_history(home, direction, forced, diff, &before, after)?;
    }
    save_state(
        home,
        &SyncState {
            version: SYNC_STATE_VERSION,
            bundle: bundle_val,
            live,
        },
    )?;
    println!("t3-settings sync: applied the portable bundle to live T3 settings");
    Ok(())
}

fn sync(
    policy: &Policy,
    home: &Path,
    base_dir: &Path,
    input: Option<PathBuf>,
    flags: SyncFlags,
) -> Result<()> {
    let SyncFlags {
        dry_run,
        force_apply,
        force_capture,
        allow_version_mismatch,
        no_capture,
    } = flags;
    let bundle_path = input.unwrap_or_else(|| home.join(".config/t3code/portable-settings.json"));
    let Some(mut bundle) = read_bundle_file(&bundle_path)? else {
        println!(
            "t3-settings sync: no portable bundle at {}; apply editable dotfiles to restore T3 preferences",
            bundle_path.display()
        );
        return Ok(());
    };
    validate_bundle(policy, &bundle)?;
    // Older bundles and sync records predate default pruning. Normalizing both
    // sides before comparing keeps that representation change from looking like
    // an edit on every machine that receives a pruned bundle.
    let defaults = if bundle.version == 1 && base_dir.join("userdata").try_exists()? {
        match crate::t3_defaults::load(home, base_dir) {
            DefaultsStatus::Ready(defaults) => defaults,
            DefaultsStatus::VersionMismatch { app, server } => {
                if !allow_version_mismatch {
                    eprintln!(
                        "t3-settings sync: T3 app {app} and server {server} versions differ; restart T3 and run sync again. Leaving settings and sync state unchanged"
                    );
                    return Ok(());
                }
                eprintln!(
                    "t3-settings sync: T3 app {app} and server {server} versions differ; continuing without default pruning because --allow-version-mismatch was given"
                );
                None
            }
        }
    } else {
        None
    };
    if let Some(defaults) = &defaults {
        prune_defaults(&mut bundle.client, &defaults.client);
        prune_defaults(&mut bundle.server, &defaults.server);
    }
    let bundle_val = bundle_value(&bundle)?;
    let mut load = load_state(home);
    let live_bundle = if base_dir.join("userdata").try_exists()? {
        let mut live = capture(policy, home, base_dir, defaults.as_ref(), bundle.version)?;
        keep_absent_projects(&mut live, &synced_projects(&load, &bundle), home);
        Some(live)
    } else {
        None
    };
    let live_val = live_bundle.as_ref().map(bundle_value).transpose()?;
    let raw_state = match &load {
        StateLoad::Present(state) => Some((state.bundle.clone(), state.live.clone())),
        _ => None,
    };
    if let Some(defaults) = &defaults
        && let StateLoad::Present(state) = &mut load
    {
        normalize_bundle_value(&mut state.bundle, defaults);
        if let Some(live) = state.live.as_mut() {
            normalize_bundle_value(live, defaults);
        }
    }
    let state_dirty = match (&raw_state, &load) {
        (Some((bundle, live)), StateLoad::Present(state)) => {
            state.bundle != *bundle || state.live != *live
        }
        _ => false,
    };
    let mut decision = decide(&load, live_val.as_ref(), &bundle_val);
    // The force flags resolve a conflict, not a decided direction: a flag
    // aimed at the side that did not change would silently destroy the side
    // that did, so outside a conflict the natural decision stands.
    if decision == Decision::Conflict {
        if force_capture {
            ensure!(
                live_bundle.is_some(),
                "t3-settings sync --force-capture needs live T3 userdata"
            );
            decision = Decision::CaptureLive;
        } else if force_apply {
            decision = if live_bundle.is_none() {
                Decision::Provision
            } else {
                Decision::ApplyBundle
            };
        }
    } else if force_capture || force_apply {
        let flag = if force_capture {
            "--force-capture"
        } else {
            "--force-apply"
        };
        println!(
            "t3-settings sync: ignoring {flag} outside a conflict; taking the decided direction"
        );
    }
    // Adoption and plain applies push the bundle down; adoption only adds a
    // backup notice since there is no previous sync record to compare against.
    let adopting = matches!(decision, Decision::AdoptBundle);
    match decision {
        Decision::InSync => {
            if dry_run {
                println!("t3-settings sync: live settings and portable bundle match (dry run)");
                if native_password_stale(home, base_dir)? {
                    println!(
                        "t3-settings sync: would refresh the native OpenCode service password in live settings (dry run)"
                    );
                }
                return Ok(());
            }
            // The service credential is excluded from sync comparisons, so a
            // rotation would otherwise go unnoticed on this path. The refresh
            // leaves an audit entry: portable snapshots cannot show a
            // password change, and raw snapshots must not archive secrets.
            if ensure_native_password(home, base_dir)? {
                println!(
                    "t3-settings sync: refreshed the native OpenCode service password in live settings"
                );
                let snapshot = live_val
                    .as_ref()
                    .context("t3-settings sync: live T3 settings vanished")?;
                record_history(
                    home,
                    "password",
                    false,
                    vec![
                        "refreshed the native OpenCode service password in live settings"
                            .to_owned(),
                    ],
                    snapshot,
                    snapshot,
                )?;
            }
            // Drop defaults that older bundles still spell out even when no
            // setting changed, so every machine converges on the pruned form.
            // The apply hook must not modify its chezmoi-managed bundle.
            if !no_capture && write_bundle_file(&bundle_path, base_dir, &bundle)? {
                println!("t3-settings sync: normalized the portable bundle");
            }
            // Refresh stale records (manual capture/apply converge the sides
            // without recording state) so the next change compares correctly.
            let stale = state_dirty
                || match &load {
                    StateLoad::Present(state) => {
                        state.bundle != bundle_val || state.live != live_val
                    }
                    _ => true,
                };
            if stale {
                save_state(
                    home,
                    &SyncState {
                        version: SYNC_STATE_VERSION,
                        bundle: bundle_val,
                        live: live_val,
                    },
                )?;
                println!(
                    "t3-settings sync: live settings and portable bundle match; recorded sync state"
                );
            } else {
                println!("t3-settings sync: already in sync; nothing to do");
            }
            Ok(())
        }
        Decision::Provision => {
            if dry_run {
                println!(
                    "t3-settings sync: would apply the portable bundle to fresh T3 userdata (dry run)"
                );
                return Ok(());
            }
            println!(
                "t3-settings sync: no live T3 settings; provisioning from the portable bundle"
            );
            sync_apply_and_snapshot(
                &SyncTarget {
                    policy,
                    home,
                    base_dir,
                    defaults: defaults.as_ref(),
                },
                bundle,
                bundle_val,
                None,
                force_apply,
                "apply",
            )
        }
        Decision::CaptureLive => {
            let live = live_bundle.context("t3-settings sync: live T3 settings vanished")?;
            let live_v = live_val.context("t3-settings sync: live T3 settings vanished")?;
            let diff = diff_summary(&bundle_val, &live_v);
            if no_capture {
                if dry_run {
                    println!(
                        "t3-settings sync: would leave live-only changes uncaptured because --no-capture was given (dry run)"
                    );
                } else {
                    eprintln!(
                        "t3-settings sync: live T3 settings changed; leaving the portable bundle unchanged because --no-capture was given. Run `chezmoi re-add ~/.config/t3code/portable-settings.json` to capture them"
                    );
                }
                print_diff(&diff);
                return Ok(());
            }
            if dry_run {
                println!(
                    "t3-settings sync: would capture live settings into the portable bundle (dry run)"
                );
                print_diff(&diff);
                return Ok(());
            }
            if write_bundle_file(&bundle_path, base_dir, &live)? {
                print_diff(&diff);
                record_history(home, "capture", force_capture, diff, &bundle_val, &live_v)?;
            }
            save_state(
                home,
                &SyncState {
                    version: SYNC_STATE_VERSION,
                    bundle: live_v.clone(),
                    live: Some(live_v),
                },
            )?;
            println!(
                "t3-settings sync: captured live T3 settings into {}",
                bundle_path.display()
            );
            if force_capture {
                println!(
                    "t3-settings sync: live settings won the conflict; run `chezmoi re-add ~/.config/t3code/portable-settings.json` to save them to the source"
                );
            }
            Ok(())
        }
        Decision::ApplyBundle | Decision::AdoptBundle => {
            let live_v = live_val.context("t3-settings sync: live T3 settings vanished")?;
            let diff = diff_summary(&live_v, &bundle_val);
            let (direction, target) = if adopting {
                ("adopt", "over unrecorded live settings")
            } else {
                ("apply", "to live T3 settings")
            };
            if adopting {
                println!(
                    "t3-settings sync: no previous sync record; backing up live settings to history, then adopting the portable bundle"
                );
            }
            if dry_run {
                println!(
                    "t3-settings sync: would {direction} the portable bundle {target} (dry run)"
                );
                print_diff(&diff);
                return Ok(());
            }
            if adopting {
                print_diff(&diff);
            }
            sync_apply_and_snapshot(
                &SyncTarget {
                    policy,
                    home,
                    base_dir,
                    defaults: defaults.as_ref(),
                },
                bundle,
                bundle_val,
                Some(live_v),
                force_apply,
                direction,
            )
        }
        Decision::Conflict => {
            let live_v = live_val.context("t3-settings sync: live T3 settings vanished")?;
            // decide() only reports a conflict against a previous sync record
            // or an unusable one; without a record there is no baseline, so
            // the full sides render instead of changes.
            let (live_base, bundle_base) = match &load {
                StateLoad::Present(state) => (state.live.as_ref(), Some(&state.bundle)),
                _ => {
                    eprintln!(
                        "warning: T3 sync record is missing or unusable; stopping instead of picking a winner"
                    );
                    (None, None)
                }
            };
            if bundle_base.is_some_and(|base| base["version"] != bundle_val["version"]) {
                eprintln!(
                    "t3-settings sync: bundle format changed; a pruned legacy baseline cannot prove which snapshot values changed. Resolve this format transition explicitly with --force-apply or --force-capture"
                );
            }
            let mut combined = vec!["live changes since last sync:".to_owned()];
            combined.extend(diff_summary(live_base.unwrap_or(&Value::Null), &live_v));
            combined.push("bundle changes since last sync:".to_owned());
            combined.extend(diff_summary(
                bundle_base.unwrap_or(&Value::Null),
                &bundle_val,
            ));
            if dry_run {
                println!("t3-settings sync: would stop on conflicting changes (dry run)");
                print_diff(&combined);
                return Ok(());
            }
            eprintln!(
                "t3-settings sync: CONFLICT — live settings and the portable bundle both changed; doing nothing"
            );
            print_diff(&combined);
            let duplicate = last_history_entry(home)
                .is_some_and(|entry| entry.direction == "conflict" && entry.diff == combined);
            if !duplicate {
                record_history(home, "conflict", false, combined, &bundle_val, &live_v)?;
            }
            bail!(
                "resolve with `t3-settings sync --force-capture` (live settings win) or `t3-settings sync --force-apply` (bundle wins); details archived under {}",
                history_dir(home).display()
            );
        }
    }
}

fn capture_destination(output: &Path, base_dir: &Path) -> Result<PathBuf> {
    let output = std::path::absolute(output)?;
    let parent = output
        .parent()
        .context("Capture output needs a parent directory")?;
    fs::create_dir_all(parent)?;
    let output = fs::canonicalize(parent)?.join(
        output
            .file_name()
            .context("Capture output needs a filename")?,
    );
    ensure!(
        !output.starts_with(fs::canonicalize(base_dir.join("userdata"))?),
        "Capture output must be outside live T3 userdata"
    );
    Ok(output)
}

pub fn run(base_dir: Option<PathBuf>, operation: Operation) -> Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    let base_dir = resolve_base_dir(&home, base_dir);
    let default_bundle = home.join(".config/t3code/portable-settings.json");
    let policy = Policy::new();
    match operation {
        Operation::Capture { output, if_running } => {
            if skip_when_stopped(if_running, &base_dir, "capture")? {
                return Ok(());
            }
            let output = output.unwrap_or(default_bundle);
            let output = capture_destination(&output, &base_dir)?;
            let mut bundle = capture(&policy, &home, &base_dir, None, SNAPSHOT_VERSION)?;
            let old = read_bundle_file(&output).unwrap_or_else(|error| {
                eprintln!(
                    "warning: could not read the previous bundle ({error:#}); projects checked out only on other hosts drop out of this capture"
                );
                None
            });
            if let Some(old) = &old {
                keep_absent_projects(&mut bundle, &old.projects, &home);
            }
            validate_bundle(&policy, &bundle)?;
            let new_val = bundle_value(&bundle)?;
            let before: Value = old
                .and_then(|old| bundle_value(&old).ok())
                .unwrap_or(Value::Null);
            if write_bundle_file(&output, &base_dir, &bundle)? {
                record_history(
                    &home,
                    "capture",
                    false,
                    diff_summary(&before, &new_val),
                    &before,
                    &new_val,
                )?;
                println!(
                    "Captured allowed settings and {} projects into {}",
                    bundle.projects.len(),
                    output.display()
                );
            } else {
                println!("Portable bundle already matches live settings; nothing to do");
            }
        }
        Operation::Apply {
            input,
            dry_run,
            remove_absent,
        } => {
            let input = input.unwrap_or(default_bundle);
            let bundle = serde_json::from_slice(
                &fs::read(&input).with_context(|| format!("Reading {}", input.display()))?,
            )
            .context("Parsing portable T3 bundle")?;
            apply(
                &policy,
                bundle,
                &home,
                &base_dir,
                dry_run,
                true,
                remove_absent,
            )?;
            copy_hex_dictionary(&home, &base_dir, dry_run);
        }
        Operation::Sync {
            input,
            dry_run,
            force_apply,
            force_capture,
            allow_version_mismatch,
            no_capture,
            if_running,
        } => {
            if skip_when_stopped(if_running, &base_dir, "sync")? {
                return Ok(());
            }
            sync(
                &policy,
                &home,
                &base_dir,
                input,
                SyncFlags {
                    dry_run,
                    force_apply,
                    force_capture,
                    allow_version_mismatch,
                    no_capture,
                },
            )?;
            copy_hex_dictionary(&home, &base_dir, dry_run);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t3_cli_must_match_the_running_server_version() -> Result<()> {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir()?;
        let home = root.path().join("home");
        let base_dir = home.join(".t3");
        let binary = base_dir.join("runtime/versions/0.1.3-nightly.1/t3");
        fs::create_dir_all(binary.parent().unwrap())?;
        fs::write(&binary, "")?;
        fs::create_dir_all(home.join(".local/bin"))?;
        let link = home.join(".local/bin/t3");
        symlink(&binary, &link)?;

        ensure_cli_matches_server(
            &json!({"serverVersion": "0.1.3-nightly.1"}),
            &home,
            &base_dir,
        )?;
        let error = ensure_cli_matches_server(
            &json!({"serverVersion": "0.1.4-nightly.2"}),
            &home,
            &base_dir,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("0.1.3-nightly.1"), "{error}");
        assert!(error.contains("0.1.4-nightly.2"), "{error}");
        assert!(error.contains(&link.display().to_string()), "{error}");
        assert!(
            error.contains(
                &base_dir
                    .join("runtime/versions/0.1.4-nightly.2/t3")
                    .display()
                    .to_string()
            ),
            "{error}"
        );

        let linked_base = home.join("linked-t3");
        symlink(&base_dir, &linked_base)?;
        ensure_cli_matches_server(
            &json!({"serverVersion": "0.1.3-nightly.1"}),
            &home,
            &linked_base,
        )?;

        fs::remove_file(&link)?;
        let unmanaged = home.join("unmanaged-t3");
        crate::test_support::executable(&unmanaged, "#!/bin/sh\necho 't3 v0.1.4-nightly.2'\n");
        symlink(&unmanaged, &link)?;
        ensure_cli_matches_server(
            &json!({"serverVersion": "0.1.4-nightly.2"}),
            &home,
            &base_dir,
        )?;
        let error = ensure_cli_matches_server(
            &json!({"serverVersion": "0.1.5-nightly.3"}),
            &home,
            &base_dir,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("0.1.4-nightly.2"), "{error}");
        assert!(error.contains("0.1.5-nightly.3"), "{error}");

        fs::remove_file(&link)?;
        let broken = home.join("broken-t3");
        crate::test_support::executable(&broken, "#!/bin/sh\nexit 1\n");
        symlink(&broken, &link)?;
        ensure_cli_matches_server(
            &json!({"serverVersion": "0.1.6-nightly.4"}),
            &home,
            &base_dir,
        )?;

        // A stale launcher is harmless when the running server ships its own CLI.
        let newer = base_dir.join("runtime/versions/0.1.4-nightly.2/t3");
        fs::create_dir_all(newer.parent().unwrap())?;
        fs::write(&newer, "")?;
        let runtime = json!({"serverVersion": "0.1.4-nightly.2"});
        assert_eq!(server_cli(&runtime, &home, &base_dir), newer);
        ensure_cli_matches_server(&runtime, &home, &base_dir)?;
        Ok(())
    }

    #[test]
    fn a_hanging_cli_version_probe_gives_up() {
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("t3");
        crate::test_support::executable(&script, "#!/bin/sh\nsleep 30\n");
        let started = Instant::now();
        assert_eq!(
            reported_cli_version_within(&script, Duration::from_millis(100)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_descendant_holding_stdout_does_not_stall_the_probe() {
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("t3");
        crate::test_support::executable(&script, "#!/bin/sh\nsleep 2 &\necho 't3 v9.9.9'\n");
        assert_eq!(
            reported_cli_version_within(&script, Duration::from_secs(1)),
            Some("9.9.9".to_string())
        );
    }

    #[test]
    fn a_stale_server_record_is_not_running() {
        assert!(runtime_is_live(&json!({})));
        assert!(runtime_is_live(&json!({"pid": std::process::id()})));
        assert!(!runtime_is_live(&json!({"pid": 0})));
        assert!(!runtime_is_live(&json!({"pid": i64::MAX})));
    }

    #[test]
    fn startup_reapplies_the_tool_filter_only_to_owned_opencode() -> Result<()> {
        let root = tempfile::tempdir()?;
        let base_dir = root.path().join(".t3");
        let path = root.path().join("t3-opencode.json");
        let settings_path = base_dir.join("userdata/settings.json");
        let managed = json!({"name": "OPENCODE_CONFIG", "value": path, "sensitive": false});

        configure_owned_opencode(&base_dir, &path)?;
        let mut settings: Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
        assert_eq!(
            settings["providerInstances"]["opencode"],
            json!({"driver": "opencode", "environment": [managed]})
        );

        let other_variable = json!({"name": "OTHER", "value": "keep", "sensitive": false});
        settings["providerInstances"]["opencode"]["config"] =
            json!({"serverUrl": " http://127.0.0.1:14096 "});
        settings["providerInstances"]["opencode"]["environment"] = json!([managed, other_variable]);
        settings["providerInstances"]["custom"] = json!({
            "driver": "opencode",
            "config": {"serverPassword": "keep"},
            "environment": [other_variable],
        });
        settings["providerInstances"]["alternate"] = json!({
            "driver": "opencode",
            "environment": [{"name": "OPENCODE_CONFIG", "value": "/custom/config.json"}],
        });
        fs::write(&settings_path, json_bytes(&settings)?)?;
        configure_owned_opencode(&base_dir, &path)?;
        let bytes = fs::read(&settings_path)?;
        let updated: Value = serde_json::from_slice(&bytes)?;
        settings["providerInstances"]["opencode"]["environment"] = json!([other_variable]);
        settings["providerInstances"]["custom"]["environment"] = json!([other_variable, managed]);
        assert_eq!(updated, settings);
        configure_owned_opencode(&base_dir, &path)?;
        assert_eq!(fs::read(&settings_path)?, bytes);
        Ok(())
    }

    #[test]
    fn native_credentials_only_replace_matching_local_enabled_opencode() -> Result<()> {
        let root = tempfile::tempdir()?;
        let config = root.path().join(".config/opencode");
        fs::create_dir_all(&config)?;
        fs::write(
            config.join("service.json"),
            r#"{"password":"generated-private"}"#,
        )?;
        let mut settings = json!({"providerInstances": {
            "native": {"driver":"opencode","enabled":true,"config":{"serverUrl":"http://127.0.0.1:14096","serverPassword":"stale","other":"keep"}},
            "remote": {"driver":"opencode","enabled":true,"config":{"serverUrl":"http://example.test:14096","serverPassword":"remote"}},
            "other-port": {"driver":"opencode","enabled":true,"config":{"serverUrl":"http://localhost:17000","serverPassword":"other"}},
            "disabled": {"driver":"opencode","enabled":false,"config":{"serverUrl":"http://localhost:14096","serverPassword":"disabled"}}
        }});
        configure_native_opencode(&mut settings, root.path())?;
        let providers = &settings["providerInstances"];
        assert_eq!(
            providers["native"]["config"]["serverPassword"],
            "generated-private"
        );
        assert_eq!(providers["native"]["config"]["other"], "keep");
        for (id, password) in [
            ("remote", "remote"),
            ("other-port", "other"),
            ("disabled", "disabled"),
        ] {
            assert_eq!(providers[id]["config"]["serverPassword"], password);
        }
        let policy = Policy::new();
        let portable = policy.capture_entries("provider", &settings, "providerInstances")?;
        assert!(
            portable
                .values()
                .all(|provider| provider["config"].get("serverPassword").is_none())
        );
        settings["providerInstances"]
            .as_object_mut()
            .unwrap()
            .remove("native");
        fs::remove_file(config.join("service.json"))?;
        configure_native_opencode(&mut settings, root.path())?;
        Ok(())
    }

    #[test]
    fn capture_rejects_malformed_server_records_without_printing_values() {
        let policy = Policy::new();
        for (key, name) in [
            ("providerInstances", "provider"),
            ("projectSettingsOverrides", "projectSettings"),
        ] {
            assert!(
                policy
                    .capture_entries(name, &object(), key)
                    .unwrap()
                    .is_empty()
            );
            for value in [Value::Null, json!([]), json!(false), json!("private-value")] {
                let error = policy
                    .capture_entries(name, &json!({key: value}), key)
                    .unwrap_err()
                    .to_string();
                assert_eq!(error, format!("Expected an object at server.{key}"));
            }
        }
    }

    #[test]
    fn allowlist_excludes_nested_credentials_and_future_fields() {
        let policy = Policy::new();
        let source = json!({"driver":"opencode", "enabled":false, "environment":[{"name":"KEY", "value":"secret"}], "config":{"serverUrl":"http://localhost:14096", "serverPassword":"secret", "futureCredential":"secret"}});
        let mut excluded = ExcludedFields::default();
        let selected = policy
            .select(
                &source,
                &policy.0["provider"],
                "providers.opencode",
                &mut excluded,
            )
            .unwrap();
        assert_eq!(
            selected,
            json!({"driver":"opencode", "enabled":false, "config":{"serverUrl":"http://localhost:14096"}})
        );
        assert!(policy.validate("provider", &source).is_err());
        assert!(validate_provider(
            &json!({"driver":"opencode", "config":{"serverUrl":"http://user:secret@localhost"}}),
            None
        )
        .is_err());
        assert_eq!(
            excluded.unknown,
            BTreeSet::from(["providers.opencode.config.futureCredential".to_owned()])
        );
        let error = policy
            .validate("provider", &source)
            .unwrap_err()
            .to_string();
        assert!(error.contains("provider.config.futureCredential"));
        assert!(error.contains("provider.config.serverPassword"));
        assert!(!error.contains("secret"));
    }

    #[test]
    fn tool_call_visibility_is_portable() {
        let policy = Policy::new();
        let client = json!({"toolCallVisibility": "showAll"});
        let mut excluded = ExcludedFields::default();
        let selected = policy
            .select(&client, &policy.0["client"], "client", &mut excluded)
            .unwrap();
        assert_eq!(selected, client);
        assert!(excluded.unknown.is_empty());
        policy.validate("client", &selected).unwrap();
    }

    #[test]
    fn dictation_preferences_are_portable() {
        let policy = Policy::new();
        assert_portable(
            &policy,
            "client",
            json!({
                "speechCorrectionWord": "correct",
                "speechLanguage": "auto",
                "speechPostProcessingPrompt": {"mode": "custom", "customInstructions": "Keep punctuation"},
                "speechRemoveFillerWords": true,
                "speechSilenceFiltering": true,
                "speechTranslateToEnglish": false,
                "voiceShortcutMode": "auto"
            }),
        );
        policy
            .validate(
                "server",
                &json!({"speechPostProcessingModelSelection": {
                    "instanceId": "opencode",
                    "model": "example",
                    "options": [{"id": "variant", "value": "high"}]
                }}),
            )
            .unwrap();
    }

    #[test]
    fn microphone_devices_are_device_local() {
        let policy = Policy::new();
        let devices = json!({
            "voiceMicrophone": "device-specific-id",
            "voiceMicrophones": [{"kind": "device", "deviceId": "device-specific-id", "label": "USB mic"}]
        });
        let mut excluded = ExcludedFields::default();
        let selected = policy
            .select(&devices, &policy.0["client"], "client", &mut excluded)
            .unwrap();
        assert_eq!(selected, object());
        assert!(excluded.unknown.is_empty());
        assert_eq!(
            excluded.ignored,
            BTreeSet::from(
                ["client.voiceMicrophone", "client.voiceMicrophones"].map(str::to_owned)
            )
        );

        let mut client = devices.clone();
        policy.merge_section_with("client", &mut client, &object(), true);
        assert_eq!(client, devices);
    }

    #[test]
    fn project_sidebar_timestamps_and_tracked_folders_are_device_local() {
        let policy = Policy::new();
        let source = json!({
            "id": "project",
            "workspaceRoot": "/home/user/repo",
            "title": "repo",
            "trackedFolders": [{"path": "/mnt/local/extra", "name": "extra"}],
            "pinnedAt": "2026-11-04T09:00:00.000Z",
            "archivedAt": null,
            "createdAt": "2026-10-01T09:00:00.000Z",
            "updatedAt": "2026-11-04T09:00:00.000Z",
            "deletedAt": null
        });
        let mut excluded = ExcludedFields::default();
        let selected = policy
            .select(
                &source,
                &policy.0["project"],
                "projects.project",
                &mut excluded,
            )
            .unwrap();
        assert_eq!(selected, json!({"title": "repo"}));
        assert!(excluded.unknown.is_empty());
        assert!(excluded.ignored.contains("projects.project.pinnedAt"));
        assert!(excluded.ignored.contains("projects.project.archivedAt"));
        assert!(excluded.ignored.contains("projects.project.trackedFolders"));
        assert!(
            policy
                .validate(
                    "project",
                    &json!({"trackedFolders": source["trackedFolders"]}),
                )
                .unwrap_err()
                .to_string()
                .contains("project.trackedFolders")
        );
    }

    fn assert_portable(policy: &Policy, section: &str, saved: Value) {
        let selected = policy.capture(section, &saved, section).unwrap();
        assert_eq!(selected, saved);
        policy.validate(section, &selected).unwrap();

        let mut local = object();
        policy.merge_section(section, &mut local, &selected);
        assert_eq!(local, saved);

        policy.merge_section_with(section, &mut local, &object(), true);
        assert_eq!(local, object());
    }

    #[test]
    fn pull_request_link_preference_is_portable() {
        let policy = Policy::new();
        for enabled in [true, false] {
            assert_portable(
                &policy,
                "client",
                json!({"pullRequestLinksOpenInApp": enabled}),
            );
        }
    }

    #[test]
    fn auto_resume_limited_threads_is_portable() {
        let policy = Policy::new();
        for enabled in [true, false] {
            assert_portable(
                &policy,
                "server",
                json!({"autoResumeLimitedThreads": enabled}),
            );
        }
    }

    #[test]
    fn browser_rendering_and_worktree_retention_preferences_are_portable() {
        let policy = Policy::new();
        for (section, saved) in [
            (
                "client",
                json!({
                    "browserSearchEngine": "duckduckgo",
                    "browserCustomSearchUrl": "https://search.example/?q=%s",
                    "mathRenderingEnabled": true
                }),
            ),
            (
                "server",
                json!({
                    "idleCompaction": "onReturn",
                    "storageCleanup": {"worktreeSettledAfterDays": 1}
                }),
            ),
        ] {
            assert_portable(&policy, section, saved);
        }
    }

    #[test]
    fn new_t3_preferences_are_portable() {
        let policy = Policy::new();
        for (section, saved) in [
            (
                "client",
                json!({
                    "boringSidebarEnabled": true,
                    "boringSidebarMultilineRows": true,
                    "effortDisplay": "label",
                    "threadDetailsItems": {"usage": true, "context": false},
                    "threadDetailsUsageEnabled": true
                }),
            ),
            (
                "server",
                json!({
                    "fallbackModelSelection": {"instanceId": "opencode", "model": "opencode-go/deepseek-v4.1-flash"},
                    "simlockDeviceHostsEnabled": true,
                    "backgroundCompactionEnabled": true,
                    "threadGroupsEnabled": true,
                    "snoozePresets": [
                        {"kind": "after", "minutes": 60},
                        {"kind": "at", "day": "today", "time": "18:00"}
                    ]
                }),
            ),
        ] {
            assert_portable(&policy, section, saved);
        }
    }

    #[test]
    fn language_accessibility_and_prompt_suggestions_are_portable() {
        let policy = Policy::new();
        assert_portable(
            &policy,
            "client",
            json!({
                "language": "en",
                "screenReaderAnnouncements": "status",
                "screenReaderWindowTitle": false
            }),
        );
        for enabled in [true, false] {
            assert_portable(
                &policy,
                "server",
                json!({"promptSuggestionsEnabled": enabled}),
            );
        }
    }

    #[test]
    fn provider_idle_compaction_is_portable() {
        let policy = Policy::new();
        let source =
            json!({"driver":"claudeAgent", "config":{"idleCompaction":"beforeCacheExpires"}});
        let mut excluded = ExcludedFields::default();
        let selected = policy
            .select(
                &source,
                &policy.0["provider"],
                "providers.claudeAgent",
                &mut excluded,
            )
            .unwrap();
        assert_eq!(selected, source);
        assert!(excluded.unknown.is_empty());
        let mut local = object();
        policy.merge_section("provider", &mut local, &selected);
        assert_eq!(local, source);
    }

    #[test]
    fn unknown_fields_report_nested_paths_without_ignored_subtrees_or_values() {
        let policy = Policy::new();
        let source = json!({
            "browserProfiles": [{"newSecretField":"do-not-print"}],
            "favorites": [{"provider":"codex", "model":"model", "futureOption":{"token":"do-not-print"}}],
            "providerModelPreferences": {"codex":{"hiddenModels":[], "futurePreference":"do-not-print"}}
        });
        let mut excluded = ExcludedFields::default();
        let selected = policy
            .select(&source, &policy.0["client"], "client", &mut excluded)
            .unwrap();
        assert_eq!(
            excluded.unknown,
            BTreeSet::from([
                "client.favorites[0].futureOption".to_owned(),
                "client.providerModelPreferences.codex.futurePreference".to_owned()
            ])
        );
        assert!(!format!("{:?}", excluded.unknown).contains("do-not-print"));
        assert_eq!(
            selected,
            json!({
                "favorites":[{"provider":"codex","model":"model"}],
                "providerModelPreferences":{"codex":{"hiddenModels":[]}}
            })
        );
    }

    #[test]
    fn restore_preserves_local_secrets_unknown_fields_and_absent_settings() {
        let policy = Policy::new();
        let mut local = json!({"driver":"opencode", "enabled":true, "config":{"serverPassword":"keep", "futureCredential":"keep", "serverUrl":"http://old", "binaryPath":"old"}, "environment":[{"name":"KEY", "value":"keep"}]});
        let saved = json!({"driver":"opencode", "enabled":false, "config":{"serverUrl":"http://localhost:14096"}});
        policy.merge_section("provider", &mut local, &saved);
        assert_eq!(
            local["config"],
            json!({"serverPassword":"keep", "futureCredential":"keep", "serverUrl":"http://localhost:14096", "binaryPath":"old"})
        );
        assert_eq!(local["environment"][0]["value"], "keep");
        policy.merge_section(
            "provider",
            &mut local,
            &json!({"driver":"opencode", "config":null}),
        );
        assert_eq!(
            local["config"],
            json!({"serverPassword":"keep", "futureCredential":"keep"})
        );
        let mut client = json!({"fontSizeCode":20, "onboardingCompletedAt":"keep", "browserDefaultViewport":{"_tag":"fixed", "width":1200, "height":800, "future":true}});
        let viewport = json!({"browserDefaultViewport":{"_tag":"fill"}});
        policy.merge_section("client", &mut client, &viewport);
        assert_eq!(
            client,
            json!({"fontSizeCode":20, "onboardingCompletedAt":"keep", "browserDefaultViewport":{"_tag":"fill", "width":1200, "height":800, "future":true}})
        );
        policy.merge_section_with("client", &mut client, &viewport, true);
        assert_eq!(
            client,
            json!({"onboardingCompletedAt":"keep", "browserDefaultViewport":{"_tag":"fill", "future":true}})
        );
    }

    #[test]
    fn restore_preserves_explicit_null_model_overrides() {
        let policy = Policy::new();
        for name in ["server", "projectSettings"] {
            for key in [
                "defaultModelSelection",
                "sourceControlWriterModelSelection",
                "reviewGuideModelSelection",
            ] {
                let mut local =
                    json!({key: {"instanceId":"codex", "model":"model", "future":true}});
                let saved = json!({key: null});
                policy.validate(name, &saved).unwrap();
                policy.merge_section(name, &mut local, &saved);
                assert_eq!(local, saved, "{name}.{key}");
                policy.merge_section(name, &mut local, &object());
                assert_eq!(
                    local.get(key),
                    Some(&Value::Null),
                    "An absent override stays without --remove-absent"
                );
                policy.merge_section_with(name, &mut local, &object(), true);
                assert!(
                    local.get(key).is_none(),
                    "An absent override must inherit with --remove-absent"
                );
            }
        }
    }

    #[test]
    fn restores_project_overrides_under_destination_ids() {
        let policy = Policy::new();
        let bundle: Bundle = serde_json::from_value(json!({"version":1,"client":{},"server":{},"desktop":{},"providers":{},"keybindings":[],"projects":[{"workspace_root":"~/dev/repo","attributes":{"title":"repo"},"settings":{"defaultThreadEnvMode":"worktree"}}]})).unwrap();
        let mut local = json!({"providerInstances":{"local":{"driver":"custom", "config":{"password":"keep"}}},"projectSettingsOverrides":{"new-id":{"defaultThreadEnvMode":"local", "future":true},"other-id":{"defaultThreadEnvMode":"local"}},"projectScriptOverrides":{"new-id":[],"other-id":[]}});
        restore_server(
            &policy,
            &mut local,
            &bundle,
            &[("new-id".into(), &bundle.projects[0])],
            false,
        )
        .unwrap();
        assert_eq!(
            local["projectSettingsOverrides"]["new-id"],
            json!({"defaultThreadEnvMode":"worktree", "future":true})
        );
        assert_eq!(
            local["projectSettingsOverrides"]["other-id"]["defaultThreadEnvMode"],
            "local"
        );
        assert_eq!(local["projectScriptOverrides"]["new-id"], json!([]));
        assert_eq!(
            local["providerInstances"]["local"]["config"]["password"],
            "keep"
        );
        assert!(
            validate_provider(
                &json!({"driver":"codex"}),
                Some(&json!({"driver":"opencode"}))
            )
            .is_err()
        );
    }

    #[test]
    fn hex_owns_the_t3_dictation_dictionary() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path();
        let base_dir = home.join(".t3");
        let client = base_dir.join("userdata/client-settings.json");
        fs::create_dir_all(client.parent().unwrap())?;
        fs::write(&client, r#"{"speechLanguage":"en","speechCustomWords":[]}"#)?;
        let hex = home.join(".config/hex/portable-settings.json");
        fs::create_dir_all(hex.parent().unwrap())?;
        fs::write(
            &hex,
            json!({
                "vocabulary": [
                    "Claude",
                    {"term": "T3 Code", "sounds_like": ["Tiffy code", "G3 Code"]},
                    {"term": "too long", "sounds_like": ["x".repeat(51)]},
                ],
                "dictation_processing": {"default_mode": {"replacements": [
                    {"matched_phrase": "tiffy CODE", "output": "T3 Code"},
                    {"matched_phrase": "comparaison", "output": "comparison"},
                    {"matched_phrase": "cloud", "output": "claude"},
                ]}},
            })
            .to_string(),
        )?;
        apply_hex_dictionary(home, &base_dir, false)?;
        let live: Value = serde_json::from_slice(&fs::read(&client)?)?;
        assert_eq!(live["speechLanguage"], "en");
        assert_eq!(
            live["speechCustomWords"],
            json!([
                {"term": "Claude", "aliases": ["cloud"]},
                {"term": "T3 Code", "aliases": ["Tiffy code", "G3 Code"]},
                {"term": "too long", "aliases": []},
                {"term": "comparison", "aliases": ["comparaison"]},
            ])
        );
        assert!(
            Policy::new()
                .validate("client", &json!({"speechCustomWords": []}))
                .is_err(),
            "the T3 bundle must not carry a second copy of the dictionary"
        );
        Ok(())
    }

    #[test]
    fn client_merge_restores_required_read_aloud_environment() {
        let policy = Policy::new();
        let saved = json!({"readAloud": {"provider": "off", "model": ""}});
        let mut local = json!({"readAloud": {"provider": "system", "environmentId": "env_local"}});
        merge_client_settings(&policy, &mut local, &saved, true);
        assert_eq!(local["readAloud"]["provider"], "off");
        assert_eq!(local["readAloud"]["model"], "");
        assert_eq!(local["readAloud"]["environmentId"], "env_local");

        let mut fresh = json!({});
        merge_client_settings(&policy, &mut fresh, &saved, true);
        assert_eq!(fresh["readAloud"]["environmentId"], Value::Null);

        let mut absent = json!({"language": "en"});
        merge_client_settings(&policy, &mut absent, &json!({}), true);
        assert!(absent.get("readAloud").is_none());
    }

    #[test]
    fn capture_keeps_projects_only_another_host_has_checked_out() {
        let home = tempfile::tempdir().unwrap();
        for dir in ["dev/here", "dev/dropped"] {
            fs::create_dir_all(home.path().join(dir)).unwrap();
        }
        let project = |root: &str, title: &str| json!({"workspace_root": root, "attributes": {"title": title}, "settings": {}});
        let bundle = |projects: Vec<Value>| -> Bundle {
            serde_json::from_value(json!({"version":2,"client":{},"server":{},"desktop":{},"providers":{},"keybindings":[],"projects":projects})).unwrap()
        };
        let shared = bundle(vec![
            project("~/dev/dropped", "dropped"),
            project("~/dev/elsewhere", "elsewhere"),
            project("~/dev/here", "stale title"),
        ]);
        let mut live = bundle(vec![project("~/dev/here", "here")]);
        keep_absent_projects(&mut live, &shared.projects, home.path());
        let kept: Vec<_> = live
            .projects
            .iter()
            .map(|p| {
                (
                    p.workspace_root.as_str(),
                    p.attributes["title"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            kept,
            [("~/dev/elsewhere", "elsewhere"), ("~/dev/here", "here")]
        );
    }

    #[test]
    fn another_hosts_project_update_applies_without_a_conflict() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("dev/here")).unwrap();
        let project = |root: &str| json!({"workspace_root": root, "attributes": {"title": root}, "settings": {}});
        let bundle = |a: u32, projects: Vec<Value>| -> Bundle {
            serde_json::from_value(json!({"version":2,"client":{"a":a},"server":{},"desktop":{},"providers":{},"keybindings":[],"projects":projects})).unwrap()
        };
        let synced = bundle(1, vec![project("~/dev/gone"), project("~/dev/here")]);
        let load = StateLoad::Present(SyncState {
            version: SYNC_STATE_VERSION,
            bundle: bundle_value(&synced).unwrap(),
            live: Some(bundle_value(&synced).unwrap()),
        });
        // Another host dropped ~/dev/gone, added ~/dev/new and changed a
        // setting; none of those checkouts exist here.
        let incoming = bundle(2, vec![project("~/dev/here"), project("~/dev/new")]);
        let mut live = bundle(1, vec![project("~/dev/here")]);
        keep_absent_projects(&mut live, &synced_projects(&load, &incoming), home.path());
        assert_eq!(
            decide(
                &load,
                Some(&bundle_value(&live).unwrap()),
                &bundle_value(&incoming).unwrap()
            ),
            Decision::ApplyBundle
        );
    }

    #[test]
    fn settings_the_installed_t3_never_references_are_retired() {
        let policy = Policy::new();
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("userdata")).unwrap();
        assert!(retired_fields(&policy, dir.path()).unwrap().is_empty());

        fs::write(
            dir.path().join("userdata/server-runtime.json"),
            json!({"serverVersion": "1.0"}).to_string(),
        )
        .unwrap();
        let root = dir.path().join("runtime/versions/1.0");
        fs::create_dir_all(root.join("client/assets")).unwrap();
        let keys = |section: &str| -> Vec<String> {
            policy.0[section]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(key, rule)| *key != "*" && **rule != Value::Bool(false))
                .map(|(key, _)| key.clone())
                .collect()
        };
        let client: Vec<_> = keys("client")
            .into_iter()
            .filter(|key| key != "sideThreadOpenTarget")
            .collect();
        let server: Vec<_> = keys("server")
            .into_iter()
            .filter(|key| key != "guestSharingEnabled")
            .collect();
        // A longer identifier does not keep a retired key alive.
        fs::write(
            root.join("client/assets/main.js"),
            format!("{}:1,sideThreadOpenTargetLegacy:1", client.join(":1,")),
        )
        .unwrap();
        fs::write(root.join("t3"), server.join("\0")).unwrap();

        let retired = retired_fields(&policy, dir.path()).unwrap();
        assert_eq!(
            retired,
            BTreeSet::from([
                "client.sideThreadOpenTarget".to_owned(),
                "server.guestSharingEnabled".to_owned()
            ])
        );
        let mut client = json!({"sideThreadOpenTarget": "panel", "wordWrap": true});
        let mut server = json!({"guestSharingEnabled": true, "addProjectBaseDirectory": "~"});
        drop_retired(&retired, &mut client, &mut server);
        assert_eq!(client, json!({"wordWrap": true}));
        assert_eq!(server, json!({"addProjectBaseDirectory": "~"}));
    }

    #[test]
    fn detects_a_running_or_stopped_server() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("userdata")).unwrap();
        assert!(!server_is_running(dir.path()).unwrap());

        let runtime = dir.path().join("userdata/server-runtime.json");
        fs::write(&runtime, json!({"pid": std::process::id()}).to_string()).unwrap();
        assert!(server_is_running(dir.path()).unwrap());

        fs::write(&runtime, json!({"pid": i32::MAX}).to_string()).unwrap();
        assert!(!server_is_running(dir.path()).unwrap());
    }

    #[test]
    fn if_running_skips_only_when_the_server_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("userdata")).unwrap();
        assert!(!skip_when_stopped(false, dir.path(), "sync").unwrap());
        assert!(skip_when_stopped(true, dir.path(), "sync").unwrap());

        let runtime = dir.path().join("userdata/server-runtime.json");
        fs::write(&runtime, json!({"pid": std::process::id()}).to_string()).unwrap();
        assert!(!skip_when_stopped(true, dir.path(), "sync").unwrap());

        fs::write(&runtime, json!({"pid": i32::MAX}).to_string()).unwrap();
        assert!(skip_when_stopped(true, dir.path(), "sync").unwrap());
    }

    #[test]
    fn capture_rejects_live_userdata_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let base_dir = dir.path().join("t3");
        fs::create_dir_all(base_dir.join("userdata")).unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(base_dir.join("userdata"), &alias).unwrap();
        for output in [
            base_dir.join("userdata/../userdata/settings.json"),
            alias.join("settings.json"),
        ] {
            assert!(capture_destination(&output, &base_dir).is_err());
        }
        assert!(capture_destination(&dir.path().join("source/bundle.json"), &base_dir).is_ok());
    }

    #[test]
    fn portable_paths_and_stale_write_protection() {
        assert_eq!(
            portable_path("/home/source/dev/repo", Path::new("/home/source")),
            "~/dev/repo"
        );
        assert_eq!(
            expand_path("~/dev/repo", Path::new("/home/target")),
            Path::new("/home/target/dev/repo")
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, b"{}").unwrap();
        let mut file = SettingsFile::read(path.clone(), object()).unwrap();
        file.value = json!({"fontSizeCode":14});
        fs::write(&path, b"{\"serverPassword\":\"keep\"}").unwrap();
        assert!(file.write().is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{\"serverPassword\":\"keep\"}"
        );
        let link = dir.path().join("linked-settings.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let mut file = SettingsFile::read(link.clone(), object()).unwrap();
        file.value["fontSizeCode"] = json!(14);
        assert!(file.write().unwrap());
        assert!(link.is_symlink());
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap()["serverPassword"],
            "keep"
        );
    }

    #[test]
    fn empty_managed_maps_are_stable_across_repeated_restores() {
        let policy = Policy::new();
        let saved =
            json!({"loadBalancingWeights": {}, "providerModelPreferences": {}, "favorites": []});
        let mut current = json!({"loadBalancingWeights": null, "providerModelPreferences": {}, "future-local-field": "keep"});
        policy.merge_section("client", &mut current, &saved);
        let first = current.clone();
        assert!(current.get("loadBalancingWeights").is_none());
        assert!(current.get("providerModelPreferences").is_none());
        assert_eq!(current["future-local-field"], "keep");
        for _ in 0..3 {
            policy.merge_section("client", &mut current, &saved);
            assert_eq!(current, first);
        }
    }

    fn sync_bundle(value: Value) -> Value {
        let mut bundle = value;
        bundle["version"] = json!(1);
        bundle
    }

    #[test]
    fn sync_decision_matrix() {
        let base = sync_bundle(json!({"client": {"a": 1}}));
        let live_changed = sync_bundle(json!({"client": {"a": 2}}));
        let bundle_changed = sync_bundle(json!({"client": {"a": 3}}));

        // No prior record: matching sides initialize, differing sides are
        // adopted (no common ancestor exists to call it a conflict).
        assert_eq!(
            decide(&StateLoad::Absent, Some(&base), &base),
            Decision::InSync
        );
        assert_eq!(
            decide(&StateLoad::Absent, Some(&live_changed), &base),
            Decision::AdoptBundle
        );
        // No live settings means provisioning.
        assert_eq!(decide(&StateLoad::Absent, None, &base), Decision::Provision);
        // An unusable record (corrupt or newer version) cannot prove either
        // side unchanged: agreeing sides are still in sync, but differing
        // sides stop instead of adopting.
        assert_eq!(
            decide(&StateLoad::Unusable, Some(&base), &base),
            Decision::InSync
        );
        assert_eq!(
            decide(&StateLoad::Unusable, Some(&live_changed), &base),
            Decision::Conflict
        );
        assert_eq!(
            decide(&StateLoad::Unusable, None, &base),
            Decision::Provision
        );

        let synced = SyncState {
            version: SYNC_STATE_VERSION,
            bundle: base.clone(),
            live: Some(base.clone()),
        };
        let load = StateLoad::Present(synced);
        assert_eq!(decide(&load, Some(&base), &base), Decision::InSync);
        // Only live changed: capture wins.
        assert_eq!(
            decide(&load, Some(&live_changed), &base),
            Decision::CaptureLive
        );
        // Only the bundle changed: apply wins.
        assert_eq!(
            decide(&load, Some(&base), &bundle_changed),
            Decision::ApplyBundle
        );
        // Both changed: conflict.
        assert_eq!(
            decide(&load, Some(&live_changed), &bundle_changed),
            Decision::Conflict
        );
        // Both changed, but one side already carries the other's edits.
        let both = sync_bundle(json!({"client": {"a": 2, "b": true}}));
        let live_added = sync_bundle(json!({"client": {"a": 1, "b": true}}));
        assert_eq!(
            decide(&load, Some(&live_added), &both),
            Decision::ApplyBundle
        );
        assert_eq!(
            decide(&load, Some(&both), &live_added),
            Decision::CaptureLive
        );
        let live_removed = sync_bundle(json!({"server": {}}));
        assert_eq!(
            decide(&load, Some(&live_removed), &bundle_changed),
            Decision::Conflict
        );
        // Live reappeared after a provisioning that could not snapshot it: the
        // sides agree, so this is in sync and the record is refreshed.
        let provisioned = StateLoad::Present(SyncState {
            version: SYNC_STATE_VERSION,
            bundle: base.clone(),
            live: None,
        });
        assert_eq!(decide(&provisioned, Some(&base), &base), Decision::InSync);
        // Agreeing sides are in sync even against a stale record: manual
        // capture/apply converge the sides without recording sync state.
        let stale = StateLoad::Present(SyncState {
            version: SYNC_STATE_VERSION,
            bundle: sync_bundle(json!({"client": {"a": 0}})),
            live: Some(sync_bundle(json!({"client": {"a": 0}}))),
        });
        assert_eq!(decide(&stale, Some(&base), &base), Decision::InSync);
    }

    #[test]
    fn settings_file_rejects_concurrent_modification() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("settings.json");
        fs::write(&path, b"{}")?;
        let file = SettingsFile::read(path.clone(), object())?;
        file.verify_unchanged()?;
        fs::write(&path, b"{\"a\": 1}")?;
        assert!(file.verify_unchanged().is_err());
        Ok(())
    }

    fn native_password_tree(
        root: &Path,
        service: Option<&str>,
        config: Value,
    ) -> Result<(PathBuf, PathBuf)> {
        let home = root.join("home");
        let base = root.join("t3");
        fs::create_dir_all(base.join("userdata"))?;
        if let Some(service) = service {
            fs::create_dir_all(home.join(".config/opencode"))?;
            fs::write(home.join(".config/opencode/service.json"), service)?;
        }
        fs::write(
            base.join("userdata/settings.json"),
            serde_json::to_vec(&json!({"providerInstances": {"local": config}}))?,
        )?;
        Ok((home, base))
    }

    fn native_config(server_password: Option<&str>) -> Value {
        let mut config = json!({
            "driver": "opencode",
            "enabled": true,
            "config": {"serverUrl": "http://localhost:14096/"},
        });
        if let Some(password) = server_password {
            config["config"]["serverPassword"] = json!(password);
        }
        config
    }

    #[test]
    fn ensure_native_password_injects_stale_password_once() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (home, base) = native_password_tree(
            root.path(),
            Some(r#"{"password": "rotated"}"#),
            native_config(Some("old")),
        )?;
        assert!(ensure_native_password(&home, &base)?);
        let after: Value = serde_json::from_slice(&fs::read(base.join("userdata/settings.json"))?)?;
        assert_eq!(
            after["providerInstances"]["local"]["config"]["serverPassword"],
            "rotated"
        );
        assert!(!ensure_native_password(&home, &base)?);
        Ok(())
    }

    #[test]
    fn ensure_native_password_skips_without_service_or_native_provider() -> Result<()> {
        let root = tempfile::tempdir()?;
        // Native provider but no service file: leave live settings alone.
        let (home, base) = native_password_tree(root.path(), None, native_config(Some("old")))?;
        assert!(!ensure_native_password(&home, &base)?);
        let after: Value = serde_json::from_slice(&fs::read(base.join("userdata/settings.json"))?)?;
        assert_eq!(
            after["providerInstances"]["local"]["config"]["serverPassword"],
            "old"
        );
        // Service file present but no native provider: nothing to do.
        let other = root.path().join("other");
        fs::create_dir_all(other.join("userdata"))?;
        fs::write(
            other.join("userdata/settings.json"),
            serde_json::to_vec(&json!({"providerInstances": {
                "remote": {"driver": "opencode", "enabled": true,
                           "config": {"serverUrl": "http://example.com/"}},
            }}))?,
        )?;
        assert!(!ensure_native_password(&home, &other)?);
        Ok(())
    }

    #[test]
    fn sync_diff_renders_nested_changes() {
        let old = json!({
            "client": {"a": 1, "gone": true, "nested": {"x": [1, 2]}},
            "server": {"keep": "same"},
        });
        let new = json!({
            "client": {"a": 2, "nested": {"x": [1, 2, 3]}, "added": "yes"},
            "server": {"keep": "same"},
        });
        let diff = diff_summary(&old, &new);
        assert!(diff.iter().any(|line| line == "client.a: 1 → 2"));
        assert!(
            diff.iter()
                .any(|line| line == "client.added: (absent) → \"yes\"")
        );
        assert!(
            diff.iter()
                .any(|line| line == "client.gone: true → (absent)")
        );
        assert!(
            diff.iter()
                .any(|line| line == "client.nested.x: [2 items → 3 items]")
        );
        assert!(diff_summary(&old, &old).is_empty());
    }

    #[test]
    fn sync_diff_truncates_long_values() {
        let long: String = "v".repeat(DIFF_VALUE_LIMIT + 10);
        let diff = diff_summary(&json!({"k": "short"}), &json!({"k": long}));
        assert_eq!(diff.len(), 1);
        assert!(diff[0].ends_with('…'));
    }

    #[test]
    fn sync_state_roundtrips_and_rejects_garbage() -> Result<()> {
        let home = tempfile::tempdir()?;
        assert!(matches!(load_state(home.path()), StateLoad::Absent));
        let state = SyncState {
            version: SYNC_STATE_VERSION,
            bundle: json!({"version": 1}),
            live: Some(json!({"version": 1})),
        };
        save_state(home.path(), &state)?;
        let loaded = match load_state(home.path()) {
            StateLoad::Present(loaded) => loaded,
            _ => bail!("state should load"),
        };
        assert_eq!(loaded.bundle, state.bundle);
        assert_eq!(loaded.live, state.live);
        fs::write(sync_state_path(home.path()), b"not json")?;
        assert!(matches!(load_state(home.path()), StateLoad::Unusable));
        fs::write(
            sync_state_path(home.path()),
            json!({"version": 999, "bundle": {}, "live": null}).to_string(),
        )?;
        assert!(matches!(load_state(home.path()), StateLoad::Unusable));
        Ok(())
    }

    #[test]
    fn sync_history_prunes_to_retention() -> Result<()> {
        let home = tempfile::tempdir()?;
        for index in 0..HISTORY_KEEP + 5 {
            record_history(
                home.path(),
                "capture",
                false,
                vec![format!("change {index}")],
                &json!({}),
                &json!({"index": index}),
            )?;
        }
        let names: Vec<String> = fs::read_dir(history_dir(home.path()))?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        assert_eq!(names.len(), HISTORY_KEEP);
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names.iter().max(), sorted.last());
        Ok(())
    }

    #[test]
    fn sync_conflict_history_skips_identical_reruns() -> Result<()> {
        let home = tempfile::tempdir()?;
        let diff = vec!["live changes since last sync:".to_owned()];
        assert!(last_history_entry(home.path()).is_none());
        record_history(
            home.path(),
            "conflict",
            false,
            diff.clone(),
            &json!({}),
            &json!({}),
        )?;
        let entry = last_history_entry(home.path()).context("history should load")?;
        assert_eq!(entry.direction, "conflict");
        assert_eq!(entry.diff, diff);
        // A different direction must not compare equal.
        record_history(
            home.path(),
            "capture",
            false,
            diff.clone(),
            &json!({}),
            &json!({}),
        )?;
        let entry = last_history_entry(home.path()).context("history should load")?;
        assert_eq!(entry.direction, "capture");
        Ok(())
    }

    #[test]
    fn capture_prunes_defaults_and_remove_absent_restores_them() {
        let policy = Policy::new();
        let defaults = json!({
            "client": {
                "notificationMode": "off",
                "fontSizeCode": 13,
                "browserDefaultViewport": {"_tag": "fill"},
                "snapShotShortcut": {"kind": "both-shift-keys", "metaKey": false}
            },
            "server": {"idleCompaction": "beforeCacheExpires"}
        });

        let live = json!({
            "notificationMode": "off",
            "fontSizeCode": 15,
            "browserDefaultViewport": {"_tag": "fill"},
            "snapShotShortcut": {"kind": "both-shift-keys", "metaKey": false},
            "wordWrap": true
        });
        let mut client = policy.capture("client", &live, "client").unwrap();
        prune_defaults(&mut client, &defaults["client"]);
        assert_eq!(client, json!({"fontSizeCode": 15, "wordWrap": true}));

        let mut local = json!({"notificationMode": "off", "fontSizeCode": 11, "localOnly": true});
        policy.merge_section("client", &mut local, &client);
        assert_eq!(
            local,
            json!({
                "notificationMode": "off",
                "fontSizeCode": 15,
                "localOnly": true,
                "wordWrap": true
            })
        );

        let mut reset = json!({"notificationMode": "off", "fontSizeCode": 11, "localOnly": true});
        assert!(!policy.merge_section_with("client", &mut reset, &client, true));
        assert_eq!(
            reset,
            json!({"fontSizeCode": 15, "localOnly": true, "wordWrap": true})
        );

        let mut server = policy
            .capture(
                "server",
                &json!({"idleCompaction": "beforeCacheExpires", "defaultAutoPull": true}),
                "server",
            )
            .unwrap();
        prune_defaults(&mut server, &defaults["server"]);
        assert_eq!(server, json!({"defaultAutoPull": true}));

        // Sync records written before pruning must compare equal after both
        // sides pass through the same filter. Keybindings stay untouched: T3
        // suppresses every default rule for a command that appears in its file,
        // so an absent binding does not mean "default".
        let expected = crate::t3_defaults::Defaults {
            client: defaults["client"].clone(),
            server: defaults["server"].clone(),
        };
        let mut state = json!({
            "client": {"notificationMode": "off", "fontSizeCode": 15},
            "server": {"idleCompaction": "beforeCacheExpires", "defaultAutoPull": true},
            "keybindings": [{"key": "mod+b", "command": "sidebar.toggle"}]
        });
        normalize_bundle_value(&mut state, &expected);
        assert_eq!(
            state,
            json!({
                "client": {"fontSizeCode": 15},
                "server": {"defaultAutoPull": true},
                "keybindings": [{"key": "mod+b", "command": "sidebar.toggle"}]
            })
        );
    }

    fn snapshot(server: Value) -> Bundle {
        serde_json::from_value(json!({
            "version": SNAPSHOT_VERSION,
            "client": {}, "server": server, "desktop": {},
            "providers": {}, "keybindings": [], "projects": []
        }))
        .unwrap()
    }

    #[test]
    fn snapshot_retains_explicit_default_preferences() -> Result<()> {
        let bundle = snapshot(json!({"storageCleanup": {
            "worktreeOnDelete": false,
            "worktreeOnMerge": false,
            "worktreeAfterDays": null,
            "worktreeSettledAfterDays": 4,
            "worktreeUnchanged": false,
            "worktreeKeepWhen": "uncommitted-changes"
        }}));
        validate_bundle(&Policy::new(), &bundle)?;
        let expected = bundle_value(&bundle)?;
        let mut normalized = expected.clone();
        normalize_bundle_value(
            &mut normalized,
            &Defaults {
                client: object(),
                server: bundle.server.clone(),
            },
        );
        assert_eq!(normalized, expected);
        assert!(bundle.resets_absent(false));
        Ok(())
    }

    #[test]
    fn snapshot_resets_omitted_cleanup_rules_but_preserves_local_state() -> Result<()> {
        let policy = Policy::new();
        // T3 removes default-valued keys when a toggle is turned off. A snapshot
        // must undo aggressive rules from an older bundle on the other machine.
        let mut bundle = snapshot(json!({"storageCleanup": {"worktreeSettledAfterDays": 4}}));
        let original = json!({
            "storageCleanup": {
                "worktreeOnDelete": true, "worktreeOnMerge": true,
                "worktreeAfterDays": 4, "worktreeSettledAfterDays": 0,
                "worktreeUnchanged": true, "futureRule": "keep"
            },
            "secretProviders": {"local": {"credential": "keep"}},
            "providerInstances": {"local": {"driver": "opencode", "config": {"serverPassword": "keep"}}},
            "futurePreference": true
        });
        let mut restored = original.clone();
        restore_server(
            &policy,
            &mut restored,
            &bundle,
            &[],
            bundle.resets_absent(false),
        )?;
        assert_eq!(
            restored["storageCleanup"],
            json!({
                "worktreeSettledAfterDays": 4, "futureRule": "keep"
            })
        );
        for key in ["secretProviders", "providerInstances", "futurePreference"] {
            assert_eq!(restored[key], original[key], "{key}");
        }
        let once = restored.clone();
        restore_server(
            &policy,
            &mut restored,
            &bundle,
            &[],
            bundle.resets_absent(false),
        )?;
        assert_eq!(restored, once);

        // V1 remains a sparse merge unless the caller explicitly opts in.
        bundle.version = 1;
        assert!(!bundle.resets_absent(false));
        assert!(bundle.resets_absent(true));
        let mut legacy = original.clone();
        restore_server(
            &policy,
            &mut legacy,
            &bundle,
            &[],
            bundle.resets_absent(false),
        )?;
        assert_eq!(legacy["storageCleanup"]["worktreeOnDelete"], true);
        Ok(())
    }

    #[test]
    fn snapshot_rejects_null_sections_and_future_versions() {
        let policy = Policy::new();
        let mut bundle = snapshot(object());
        bundle.server = Value::Null;
        assert!(validate_bundle(&policy, &bundle).is_err());
        bundle.server = object();
        bundle.keybindings = Value::Null;
        assert!(validate_bundle(&policy, &bundle).is_err());
        bundle.keybindings = json!([]);
        bundle.version = SNAPSHOT_VERSION + 1;
        assert!(validate_bundle(&policy, &bundle).is_err());
    }
}
