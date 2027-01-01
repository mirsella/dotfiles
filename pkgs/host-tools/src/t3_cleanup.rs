//! T3's workspaces: projectless scratch folders, worktrees, and the thread
//! state that guards every workspace removal.
//!
//! T3's own worktree cleanup stays disabled; this timer owns it instead. T3
//! still prunes its own logs and browser artifacts. T3 offers no workspace
//! lease, so each removal re-reads T3 state right before deleting. Thread data
//! in a shape this code does not know fails the run instead of being guessed at.
use crate::{
    t3_settings::Session,
    util,
    worktree_prune::{Kind, decide_once, keep, keep_unless},
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

/// Thread timestamps that count as activity. A thread resumed or touched
/// within the retention period keeps its workspace.
const ACTIVITY: &[&str] = &[
    "settledAt",
    "unsettledAt",
    "createdAt",
    "latestUserMessageAt",
    "latestRunRequestedAt",
    "latestRunStartedAt",
    "latestRunCompletedAt",
];
const IDLE: &[&str] = &[
    "idle",
    "completed",
    "interrupted",
    "failed",
    "cancelled",
    "rolled_back",
];
const BUSY: &[&str] = &["preparing", "queued", "starting", "running", "waiting"];
#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CatalogEntry {
    Thread { id: String, path: PathBuf },
    Schedule { id: String, description: String },
    Project { path: PathBuf },
    Session { id: String, path: PathBuf },
}

/// The HTTP shell omits some threads, such as archived ones in some T3
/// versions, so the database catalog lists every binding the shell must vouch for.
/// A ready shared Codex instance can remember the last checkout it served even
/// after all its thread runtimes have closed. The thread and process checks
/// still protect that path; the shared instance's last CWD is not another owner.
const CATALOG: &str = "
    SELECT 'thread' AS kind, thread_id AS id, json_extract(payload_json, '$.worktreePath') AS path, NULL AS description
    FROM orchestration_v2_projection_threads
    WHERE deleted_at IS NULL AND json_extract(payload_json, '$.worktreePath') IS NOT NULL
    UNION ALL SELECT 'schedule', thread_id, NULL,
      title || ' (' || coalesce(json_extract(schedule_json, '$.type'), 'unknown')
        || coalesce(', next ' || next_run_at, '') || ')'
    FROM scheduled_tasks
    WHERE enabled = 1 AND thread_id IS NOT NULL
      AND NOT (json_extract(schedule_json, '$.type') IS 'once'
               AND next_run_at IS NULL AND last_run_status IS 'succeeded')
    UNION ALL SELECT 'project', NULL, workspace_root, NULL
    FROM projection_projects WHERE deleted_at IS NULL
    UNION ALL SELECT 'session', s.provider_session_id, json_extract(s.payload_json, '$.cwd'), NULL
    FROM orchestration_v2_projection_provider_sessions s
    WHERE s.status != 'stopped' AND json_extract(s.payload_json, '$.cwd') IS NOT NULL
      AND NOT (
        s.driver IS 'codex' AND s.status IS 'ready'
        AND (s.provider_session_id = 'provider-session:provider-instance:'
             || s.provider_instance_id || ':shared') IS TRUE
        AND NOT EXISTS (
          SELECT 1 FROM provider_session_runtime r
          WHERE r.provider_instance_id = s.provider_instance_id OR r.thread_id = s.thread_id
             OR EXISTS (
               SELECT 1 FROM orchestration_v2_projection_provider_session_bindings b
               WHERE b.provider_session_id = s.provider_session_id AND b.thread_id = r.thread_id
             )
        )
      )";

/// Thread shells rebuilt from T3's database, for when its server is down. The
/// stored thread lacks the live fields, so they come from the runs, requests
/// and messages tables. Nothing runs while the server is down, but a run it
/// never finished or a request it never resolved still counts as busy, as does
/// any status this code does not know. The database does not record why a
/// run failed, so a thread whose last run failed is treated like one stopped by
/// a usage limit that resets within a week, or at its stored `limitRecovery`
/// reset if that is later. T3 keeps background tasks and guest messages only
/// in memory, so they are gone while the server is down. Older threads were
/// stored before `pinnedAt` and `unsettledAt` existed; T3 reads them as null.
const OFFLINE_THREADS: &str = "
    WITH runs AS (
      SELECT thread_id,
        MAX(requested_at) AS requested,
        MAX(json_extract(payload_json, '$.startedAt')) AS started,
        MAX(completed_at) AS completed,
        SUM(status NOT IN ('completed', 'interrupted', 'failed', 'cancelled', 'rolled_back'))
          AS open
      FROM orchestration_v2_projection_runs GROUP BY thread_id
    ), latest AS (
      -- SQLite takes the other columns from the row with the highest ordinal.
      SELECT thread_id, status, COALESCE(completed_at, requested_at) AS ended, MAX(ordinal)
      FROM orchestration_v2_projection_runs GROUP BY thread_id
    ), requests AS (
      SELECT thread_id, MIN(runtime_request_id) AS id
      FROM orchestration_v2_projection_runtime_requests
      WHERE status NOT IN ('cancelled', 'expired', 'resolved') GROUP BY thread_id
    ), messages AS (
      -- T3 orders a thread's latest user message by its update time.
      SELECT thread_id, MAX(MAX(created_at, COALESCE(updated_at, created_at))) AS latest
      FROM orchestration_v2_projection_messages WHERE role = 'user' GROUP BY thread_id
    ), threads AS (
      SELECT thread_id,
        json_insert(payload_json, '$.pinnedAt', NULL, '$.unsettledAt', NULL) AS payload,
        -- An unreadable reset stays as is, so parsing it fails and keeps the thread.
        COALESCE(
          strftime('%Y-%m-%dT%H:%M:%SZ', json_extract(payload_json, '$.limitRecovery.resetAt')),
          json_extract(payload_json, '$.limitRecovery.resetAt')
        ) AS recovery
      FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL
    ), limits AS (
      SELECT thread_id, MAX(
        COALESCE(threads.recovery, ''),
        CASE WHEN latest.status = 'failed'
          THEN strftime('%Y-%m-%dT%H:%M:%SZ', latest.ended, '+7 days') ELSE '' END
      ) AS reset
      FROM threads LEFT JOIN latest USING (thread_id)
    )
    SELECT json_set(t.payload,
      '$.status', CASE WHEN runs.open > 0 THEN 'running' ELSE 'idle' END,
      '$.activeRunId', NULL,
      '$.activityRunStatus', NULL,
      '$.pendingRuntimeRequest', requests.id,
      '$.pendingBackgroundTasks', json('[]'),
      '$.pendingGuestMessageCount', 0,
      '$.lastErrorClass', CASE WHEN limits.reset != '' THEN 'usage_limit' END,
      '$.usageLimitResetAt', NULLIF(limits.reset, ''),
      '$.latestUserMessageAt', messages.latest,
      '$.latestRunRequestedAt', runs.requested,
      '$.latestRunStartedAt', runs.started,
      '$.latestRunCompletedAt', runs.completed
    ) AS thread
    FROM threads t
    JOIN limits USING (thread_id)
    LEFT JOIN runs USING (thread_id)
    LEFT JOIN requests USING (thread_id)
    LEFT JOIN messages USING (thread_id)";

/// Rows of `sql` from T3's database, or None when T3 has none yet.
fn query<T: serde::de::DeserializeOwned>(database: &Path, sql: &str) -> Result<Option<Vec<T>>> {
    match fs::symlink_metadata(database) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Inspect T3 state database"),
    }
    let output = util::command_output(
        Command::new("sqlite3")
            .args(["-readonly", "-json", "-cmd", ".timeout 3000"])
            .arg(database)
            .arg(sql),
    )?;
    // sqlite3 emits no bytes for an empty result set.
    if output.is_empty() {
        return Ok(Some(Vec::new()));
    }
    Ok(Some(serde_json::from_slice(&output)?))
}

/// The catalog, or None when T3 has no state database yet.
fn read_catalog(database: &Path) -> Result<Option<Vec<CatalogEntry>>> {
    query(database, CATALOG).context("Read T3 workspace catalog")
}

/// A shell of every thread, built from the database while T3's server is down.
fn offline_shell(database: &Path) -> Result<Option<Value>> {
    #[derive(Deserialize)]
    struct Row {
        thread: String,
    }
    let Some(rows) = query::<Row>(database, OFFLINE_THREADS).context("Read T3 threads")? else {
        return Ok(None);
    };
    let threads = rows
        .into_iter()
        .map(|row| serde_json::from_str(&row.thread))
        .collect::<serde_json::Result<Vec<Value>>>()
        .context("Parse T3 threads")?;
    Ok(Some(serde_json::json!({
        "schemaVersion": 2,
        "threads": threads,
        "archivedThreads": [],
    })))
}

struct Binding {
    id: String,
    raw: PathBuf,
    resolved: PathBuf,
}

/// T3's view of which workspaces are in use.
pub struct State {
    base: PathBuf,
    scratch: PathBuf,
    bindings: Vec<Binding>,
    scheduled: BTreeMap<String, Vec<String>>,
    projects: Vec<PathBuf>,
    sessions: Vec<(String, PathBuf)>,
    /// Thread shells by ID, or None while no T3 server runs.
    threads: Option<BTreeMap<String, Value>>,
    /// Without its database T3's bindings are unknown, so nothing is removable.
    cataloged: bool,
    /// Whether to rebuild the threads from the database while no server runs.
    offline: bool,
    revoking: Option<std::thread::JoinHandle<()>>,
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(revoking) = self.revoking.take() {
            let _ = revoking.join();
        }
    }
}

impl State {
    /// With `offline`, a stopped server's threads come from its database
    /// instead of keeping every workspace a thread is bound to.
    pub fn read(base: &Path, offline: bool) -> Result<Self> {
        // Read the catalog first: a binding created in between then shows up
        // in the shell and is checked, and one the catalog lists that a later
        // shell lacks belongs to a thread T3 no longer has.
        let database = base.join("userdata/statev2.sqlite");
        let catalog = read_catalog(&database)?;
        let (shell, revoking) = match Session::open_for_cleanup(base)? {
            Some(session) => {
                let shell = session.shell(Duration::from_secs(60));
                // Revoking the short-lived session is another CLI round trip;
                // it finishes alongside the checks, and dropping the state waits.
                (
                    Some(shell?),
                    Some(std::thread::spawn(move || drop(session))),
                )
            }
            None if offline => (offline_shell(&database)?, None),
            None => (None, None),
        };
        let mut state = Self::new(base, catalog, shell)?;
        state.offline = offline;
        state.revoking = revoking;
        Ok(state)
    }

    fn new(base: &Path, catalog: Option<Vec<CatalogEntry>>, shell: Option<Value>) -> Result<Self> {
        let mut state = Self {
            base: base.to_owned(),
            scratch: resolve(&base.join("scratch"))?,
            bindings: Vec::new(),
            scheduled: BTreeMap::new(),
            projects: Vec::new(),
            sessions: Vec::new(),
            threads: None,
            cataloged: catalog.is_some(),
            offline: false,
            revoking: None,
        };
        let catalog = catalog.unwrap_or_default();
        let mut bound = BTreeSet::new();
        if let Some(mut shell) = shell {
            ensure!(shell["schemaVersion"] == 2, "Unsupported T3 shell version");
            let mut threads = BTreeMap::new();
            for key in ["threads", "archivedThreads"] {
                let Value::Array(list) = shell[key].take() else {
                    bail!("T3 shell has no {key} list");
                };
                for thread in list {
                    let id = thread["id"]
                        .as_str()
                        .context("T3 thread without an ID")?
                        .to_owned();
                    match thread.get("worktreePath") {
                        Some(Value::Null) => {}
                        Some(Value::String(path)) => {
                            bound.insert((id.clone(), PathBuf::from(path)));
                        }
                        _ => bail!("T3 thread {id} has an invalid workspace path"),
                    }
                    ensure!(
                        threads.insert(id.clone(), thread).is_none(),
                        "T3 shell lists thread {id} twice"
                    );
                }
            }
            state.threads = Some(threads);
        }
        for entry in catalog {
            match entry {
                CatalogEntry::Thread { id, path } => {
                    bound.insert((id, path));
                }
                CatalogEntry::Schedule { id, description } => {
                    state.scheduled.entry(id).or_default().push(description);
                }
                CatalogEntry::Project { path } => {
                    let resolved = resolve(&path)?;
                    // T3 registers the scratch root itself as the "No project" project.
                    if resolved != state.scratch {
                        state.projects.extend([path, resolved]);
                    }
                }
                CatalogEntry::Session { id, path } => {
                    let resolved = resolve(&path)?;
                    if path != resolved {
                        state.sessions.push((id.clone(), resolved));
                    }
                    state.sessions.push((id, path));
                }
            }
        }
        for (id, raw) in bound {
            let resolved = resolve(&raw)?;
            state.bindings.push(Binding { id, raw, resolved });
        }
        Ok(state)
    }

    /// Re-read T3 right before a removal.
    pub fn refresh(&mut self) -> Result<()> {
        *self = Self::read(&self.base, self.offline)?;
        Ok(())
    }

    /// Keep `folder` while T3 needs it: a project or open provider session in
    /// it, or a thread bound at or inside it (or above it, for scratch) that is
    /// not settled and idle since `cutoff`. A workspace no listed thread uses,
    /// such as projectless scratch or one whose thread was deleted, is left to
    /// the files' age.
    pub fn check(&self, folder: &Path, cutoff: DateTime<Utc>, kind: Kind) -> Result<()> {
        let mut owners = Vec::new();
        let mut holds = Vec::new();
        for (Binding { id, raw, resolved }, thread) in self.owners(folder, kind, &mut holds)? {
            if raw != resolved || !raw.starts_with(folder) {
                holds.push(format!("thread {id} uses an alias or a path above it"));
                continue;
            }
            let Some(thread) = thread else {
                // T3's multi-repo workspaces bind to a checkout inside the
                // folder. Require the shell to confirm that nested binding.
                if raw != folder {
                    holds.push(format!("thread {id} has an unverifiable nested path"));
                }
                continue;
            };
            if thread["worktreePath"].as_str().map(Path::new) != Some(raw.as_path()) {
                holds.push(format!("thread {id} moved while T3 state was read"));
                continue;
            }
            owners.push((id.as_str(), thread));
        }
        if let Some(threads) = &self.threads {
            holds.extend(thread_holds(threads, &owners, cutoff)?);
        }
        // A task scratch owner may have a branch; Git salvage handles it.
        if kind == Kind::T3Scratch {
            for (id, thread) in owners {
                if !field(thread, "branch")?.is_null() {
                    holds.push(format!("thread {id} has a branch"));
                }
            }
        }
        keep_unless!(holds.is_empty(), "{}", holds.join("; "));
        Ok(())
    }

    /// Keep `folder` while a T3 thread bound to it runs, waits, or was active
    /// since `cutoff`. Unlike `check`, an idle owner need not be settled:
    /// this guards build outputs, which a later build recreates.
    pub fn idle(&self, folder: &Path, cutoff: DateTime<Utc>, kind: Kind) -> Result<()> {
        let mut holds = Vec::new();
        let owners = self.owners(folder, kind, &mut holds)?;
        keep_unless!(holds.is_empty(), "{}", holds.join("; "));
        for (Binding { id, .. }, thread) in owners {
            let Some(thread) = thread else { continue };
            keep_unless!(
                !busy(thread, cutoff).with_context(|| format!("thread {id}"))?,
                "thread {id}: is running or has pending work"
            );
            for &key in ACTIVITY {
                keep_unless!(
                    timestamp(thread, key)?.is_none_or(|time| time < cutoff),
                    "thread {id} was active within the idle period"
                );
            }
        }
        Ok(())
    }

    /// Gather independent holds even when several owners share a checkout.
    fn owners(
        &self,
        folder: &Path,
        kind: Kind,
        holds: &mut Vec<String>,
    ) -> Result<Vec<(&Binding, Option<&Value>)>> {
        let scratch = matches!(kind, Kind::TaskScratch | Kind::T3Scratch);
        let overlaps =
            |path: &Path| path.starts_with(folder) || (scratch && folder.starts_with(path));
        keep_unless!(self.cataloged, "T3 has no state database to check");
        if self.projects.iter().any(|path| overlaps(path)) {
            holds.push("overlaps a registered T3 project".into());
        }
        for (id, _) in self.sessions.iter().filter(|(_, path)| overlaps(path)) {
            holds.push(format!("T3 provider session {id} uses it"));
        }
        let bindings = self
            .bindings
            .iter()
            .filter(|binding| overlaps(&binding.raw) || overlaps(&binding.resolved));
        let mut owners = Vec::new();
        let mut scheduled = BTreeSet::new();
        for binding in bindings {
            let thread = self
                .threads
                .as_ref()
                .and_then(|threads| threads.get(&binding.id));
            if let Some(schedules) = self.scheduled.get(&binding.id)
                && scheduled.insert(&binding.id)
            {
                let owner = owner_label(&binding.id, thread);
                for schedule in schedules {
                    holds.push(format!(
                        "enabled T3 schedule {} uses {owner}",
                        single_line(schedule)
                    ));
                }
            }
            owners.push((binding, thread));
        }
        if !owners.is_empty() && self.threads.is_none() {
            holds.push(
                "T3 is not running, so its threads cannot be checked; \
                 `sweep clean --t3-offline` checks them from T3's database"
                    .into(),
            );
            return Err(keep(holds.join("; ")));
        }
        Ok(owners)
    }
}

fn resolve(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "Non-absolute T3 workspace path");
    // Keep an absent descendant associated with its nearest existing ancestor.
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(canonical) => return Ok(canonical.join(path.strip_prefix(ancestor)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("Resolve T3 workspace path"),
        }
    }
    bail!("Could not resolve T3 workspace path")
}

fn field<'a>(thread: &'a Value, key: &str) -> Result<&'a Value> {
    thread.get(key).with_context(|| format!("missing {key}"))
}

fn timestamp(thread: &Value, key: &str) -> Result<Option<DateTime<Utc>>> {
    match field(thread, key)? {
        Value::Null => Ok(None),
        Value::String(time) => Ok(Some(
            DateTime::parse_from_rfc3339(time)
                .with_context(|| format!("invalid {key}"))?
                .with_timezone(&Utc),
        )),
        _ => bail!("invalid {key}"),
    }
}

/// Where a thread stands in a handoff to another machine.
#[derive(PartialEq)]
enum Handoff {
    /// Never handed off, not accepted yet, or failed: the thread still runs here.
    Here,
    /// T3 is copying the thread and its checkout.
    Leaving,
    /// The thread continues elsewhere. T3 refuses new runs on this copy and
    /// leaves its status and settlement as they were.
    Moved,
}

fn handoff(thread: &Value) -> Result<Handoff> {
    // T3 leaves the field out of threads that were never handed off.
    let Some(handoff) = thread.get("handoff").filter(|value| !value.is_null()) else {
        return Ok(Handoff::Here);
    };
    match handoff["state"].as_str() {
        Some("pending" | "failed") => Ok(Handoff::Here),
        Some("departing") => Ok(Handoff::Leaving),
        Some("departed") => Ok(Handoff::Moved),
        _ => bail!("unknown handoff state {}", handoff["state"]),
    }
}

/// When a moved thread left. T3 records no move time; a later edit of this
/// copy also advances `updatedAt`, which only keeps the workspace longer.
fn moved_at(thread: &Value) -> Result<Option<DateTime<Utc>>> {
    if handoff(thread)? != Handoff::Moved {
        return Ok(None);
    }
    let moved = timestamp(thread, "updatedAt")?.context("missing updatedAt")?;
    Ok(Some(moved))
}

/// Whether the thread runs, waits on something, is being handed to another
/// machine, or may still resume on its own.
fn busy(thread: &Value, cutoff: DateTime<Utc>) -> Result<bool> {
    let status = field(thread, "status")?
        .as_str()
        .context("invalid status")?;
    let idle = if IDLE.contains(&status) {
        true
    } else if BUSY.contains(&status) {
        false
    } else {
        bail!("unknown status {status:?}");
    };
    for key in ["activeRunId", "activityRunStatus", "pendingRuntimeRequest"] {
        if !field(thread, key)?.is_null() {
            return Ok(true);
        }
    }
    let tasks = field(thread, "pendingBackgroundTasks")?
        .as_array()
        .context("invalid pendingBackgroundTasks")?;
    let guests = field(thread, "pendingGuestMessageCount")?
        .as_u64()
        .context("invalid pendingGuestMessageCount")?;
    let handoff = handoff(thread)?;
    // A run stopped by a usage limit may resume once the limit resets, but not
    // on the copy a moved thread left behind.
    let limited = handoff != Handoff::Moved
        && field(thread, "lastErrorClass")?.as_str() == Some("usage_limit")
        && field(thread, "settledOverride")?.as_str() != Some("settled")
        && timestamp(thread, "usageLimitResetAt")?.is_some_and(|reset| reset >= cutoff);
    Ok(!idle || handoff == Handoff::Leaving || limited || !tasks.is_empty() || guests > 0)
}

fn side_chat(thread: &Value) -> bool {
    let lineage = &thread["lineage"];
    lineage["relationshipToParent"] == "fork" && lineage["sideChat"] == true
}

fn shared_checkout(chat: &Value, parent: &Value) -> bool {
    chat["worktreePath"].is_string()
        && chat["worktreePath"] == parent["worktreePath"]
        && chat["projectId"].is_string()
        && chat["projectId"] == parent["projectId"]
        && chat["lineage"]["rootThreadId"].is_string()
        && chat["lineage"]["rootThreadId"] == parent["lineage"]["rootThreadId"]
}

/// Subagents and side chats can inherit an idle parent's settlement. T3
/// represents side chats as forks, but ordinary forks own their work separately.
/// A thread handed to another machine counts as settled since it moved.
fn settled_at(
    threads: &BTreeMap<String, Value>,
    thread: &Value,
    cutoff: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>> {
    let mut current = thread;
    let mut seen = BTreeSet::new();
    let mut reopened: Option<DateTime<Utc>> = None;
    loop {
        if let Some(moved) = moved_at(current)? {
            return Ok(reopened.is_none_or(|time| time < moved).then_some(moved));
        }
        if let Some(settled) = timestamp(current, "settledAt")? {
            let latest = reopened.max(timestamp(current, "unsettledAt")?);
            return Ok(latest.is_none_or(|time| time < settled).then_some(settled));
        }
        let lineage = field(current, "lineage")?;
        let side_chat = side_chat(current);
        if (!side_chat && lineage["relationshipToParent"] != "subagent")
            || field(current, "settledOverride")?.as_str() == Some("active")
            || !field(current, "pinnedAt")?.is_null()
        {
            return Ok(None);
        }
        let Some((id, parent)) = lineage["parentThreadId"]
            .as_str()
            .and_then(|id| threads.get_key_value(id))
        else {
            return Ok(None);
        };
        if side_chat {
            if !shared_checkout(current, parent) {
                return Ok(None);
            }
            // Reopening a side chat after its parent settled is independent work.
            reopened = reopened.max(timestamp(current, "unsettledAt")?);
        }
        if !seen.insert(id)
            || parent["projectId"] != thread["projectId"]
            || parent["lineage"]["rootThreadId"] != thread["lineage"]["rootThreadId"]
            || busy(parent, cutoff)?
        {
            return Ok(None);
        }
        current = parent;
    }
}

fn single_line(text: &str) -> String {
    text.replace(char::is_control, " ")
}

fn owner_label(id: &str, thread: Option<&Value>) -> String {
    match thread.and_then(|t| t["title"].as_str()) {
        Some(title) => format!("thread {id} ({})", single_line(title)),
        None => format!("thread {id}"),
    }
}

const UNSETTLED: &str = "is not settled";

fn thread_holds(
    threads: &BTreeMap<String, Value>,
    owners: &[(&str, &Value)],
    cutoff: DateTime<Utc>,
) -> Result<Vec<String>> {
    // A previous owner may be unsettled while a different thread is currently
    // running in the same workspace. Report the live owner first.
    let mut holds = Vec::new();
    for &(id, thread) in owners {
        let label = || owner_label(id, Some(thread));
        if busy(thread, cutoff).with_context(label)? {
            holds.push((
                id,
                thread,
                true,
                "is running or has pending work".to_owned(),
            ));
        } else if let Err(reason) =
            decide_once(check_idle_thread(threads, thread, cutoff)).with_context(label)?
        {
            holds.push((id, thread, false, reason.reason));
        }
    }
    if holds.is_empty() {
        return Ok(Vec::new());
    }

    // Group only the inherited wait. A chat with its own hold stays visible.
    let parents: BTreeMap<_, _> = holds
        .iter()
        .filter(|(_, owner, ..)| !side_chat(owner))
        .map(|&(id, owner, ..)| (id, owner))
        .collect();
    let mut counts = BTreeMap::<_, usize>::new();
    holds.retain(|(_, chat, _, reason)| {
        if reason == UNSETTLED
            && side_chat(chat)
            && let Some(id) = chat["lineage"]["parentThreadId"].as_str()
            && let Some((&parent_id, parent)) = parents.get_key_value(id)
            && shared_checkout(chat, parent)
            && parent["settledAt"].is_null()
        {
            *counts.entry(parent_id).or_default() += 1;
            return false;
        }
        true
    });
    holds.sort_by_key(|(_, _, running, _)| !running);
    Ok(holds
        .into_iter()
        .map(|(id, thread, _, reason)| {
            let suffix = match counts.get(id) {
                None => String::new(),
                Some(1) => " (1 side chat)".to_owned(),
                Some(n) => format!(" ({n} side chats)"),
            };
            format!("{}: {reason}{suffix}", owner_label(id, Some(thread)))
        })
        .collect())
}

fn check_idle_thread(
    threads: &BTreeMap<String, Value>,
    thread: &Value,
    cutoff: DateTime<Utc>,
) -> Result<()> {
    keep_unless!(field(thread, "pinnedAt")?.is_null(), "is pinned");
    match field(thread, "settledOverride")? {
        Value::Null => {}
        Value::String(value) if value == "settled" => {}
        Value::String(value) if value == "active" => {
            keep_unless!(handoff(thread)? == Handoff::Moved, "is marked active");
        }
        other => bail!("unknown settledOverride {other}"),
    }
    keep_unless!(field(thread, "deletedAt")?.is_null(), "is being deleted");
    // A snoozed thread comes back on its own when the snooze ends.
    keep_unless!(
        timestamp(thread, "snoozedUntil")?.is_none_or(|until| until < cutoff),
        "is snoozed"
    );
    let settled = settled_at(threads, thread, cutoff)?.ok_or_else(|| keep(UNSETTLED))?;
    keep_unless!(settled < cutoff, "settled within the retention period");
    for &key in ACTIVITY {
        let time = timestamp(thread, key)?;
        ensure!(
            key != "createdAt" || time.is_some(),
            "missing creation time"
        );
        keep_unless!(time.is_none_or(|time| time < cutoff), "has a recent {key}");
    }
    Ok(())
}

impl State {
    /// Newest activity of every thread binding, for estimating when a
    /// workspace becomes idle. Unparseable timestamps are skipped.
    pub fn activity(&self) -> Vec<(PathBuf, SystemTime)> {
        let Some(threads) = &self.threads else {
            return Vec::new();
        };
        let mut activity = Vec::new();
        for binding in &self.bindings {
            let Some(thread) = threads.get(&binding.id) else {
                continue;
            };
            let newest = ACTIVITY
                .iter()
                .filter_map(|key| timestamp(thread, key).ok().flatten())
                .chain(moved_at(thread).ok().flatten())
                .max();
            if let Some(newest) = newest {
                for path in [&binding.raw, &binding.resolved] {
                    activity.push((path.clone(), newest.into()));
                }
            }
        }
        activity
    }

    /// Markdown links to the T3 threads that use `path` or a folder inside or
    /// above it: threads first, then subagents, each newest first; at most
    /// `limit`, then how many more there are.
    pub fn thread_links(&self, path: &Path, limit: usize) -> Vec<String> {
        let Some(threads) = &self.threads else {
            return Vec::new();
        };
        let environment = fs::read_to_string(self.base.join("userdata/environment-id"))
            .ok()
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        let overlaps = |bound: &Path| bound.starts_with(path) || path.starts_with(bound);
        let mut seen = BTreeSet::new();
        let mut found = Vec::new();
        for binding in &self.bindings {
            if !(overlaps(&binding.raw) || overlaps(&binding.resolved))
                || !seen.insert(binding.id.as_str())
            {
                continue;
            }
            let Some(thread) = threads.get(&binding.id) else {
                continue;
            };
            // A subagent runs in its parent's workspace; its parent is the thread to open.
            let subagent = thread["lineage"]["parentThreadId"]
                .as_str()
                .and_then(|parent| threads.get(parent))
                .is_some_and(|parent| parent["worktreePath"] == thread["worktreePath"]);
            let newest = ACTIVITY
                .iter()
                .filter_map(|key| timestamp(thread, key).ok().flatten())
                .max();
            found.push((
                subagent,
                std::cmp::Reverse(newest),
                binding.id.as_str(),
                thread,
            ));
        }
        found.sort_by_key(|entry| (entry.0, entry.1));
        let mut links: Vec<_> = found
            .iter()
            .take(limit)
            .map(|(_, _, id, thread)| {
                let title = thread["title"]
                    .as_str()
                    .unwrap_or("Untitled thread")
                    .replace(['[', ']', '\\', '\r', '\n'], " ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                match &environment {
                    Some(environment) => {
                        let href = format!("t3-thread://v2/{environment}/{id}");
                        if href.contains(['(', ')']) {
                            format!("[{title}](<{href}>)")
                        } else {
                            format!("[{title}]({href})")
                        }
                    }
                    None => format!("{title} (thread {id})"),
                }
            })
            .collect();
        if found.len() > limit {
            links.push(format!("{} more", found.len() - limit));
        }
        links
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree_prune::Kept;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    fn thread(path: &Path, id: &str) -> Value {
        json!({
            "id": id, "worktreePath": path, "branch": null, "projectId": "project",
            "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": id},
            "status": "completed", "activeRunId": null, "activityRunStatus": null,
            "pendingRuntimeRequest": null, "pendingBackgroundTasks": [],
            "pendingGuestMessageCount": 0, "pinnedAt": null, "settledOverride": null,
            "deletedAt": null, "unsettledAt": null, "lastErrorClass": null,
            "usageLimitResetAt": null, "snoozedUntil": null,
            "createdAt": "2026-01-01T00:00:00Z", "settledAt": "2026-01-02T00:00:00Z",
            "latestUserMessageAt": null, "latestRunRequestedAt": null,
            "latestRunStartedAt": null, "latestRunCompletedAt": null,
        })
    }

    fn shell(threads: Vec<Value>) -> Value {
        json!({"schemaVersion": 2, "threads": threads, "archivedThreads": []})
    }

    fn bound(id: &str, path: &Path) -> CatalogEntry {
        CatalogEntry::Thread {
            id: id.into(),
            path: path.into(),
        }
    }

    fn cutoff() -> DateTime<Utc> {
        "2026-01-05T00:00:00Z".parse().unwrap()
    }

    fn check_thread(
        threads: &BTreeMap<String, Value>,
        thread: &Value,
        cutoff: DateTime<Utc>,
    ) -> Result<()> {
        let holds = thread_holds(threads, &[(thread["id"].as_str().unwrap(), thread)], cutoff)?;
        keep_unless!(holds.is_empty(), "{}", holds.join("; "));
        Ok(())
    }

    /// Whether a check kept the folder; any other failure fails the test.
    fn kept<T>(result: Result<T>) -> bool {
        match result {
            Ok(_) => false,
            Err(error) if error.downcast_ref::<Kept>().is_some() => true,
            Err(error) => panic!("unexpected failure: {error:#}"),
        }
    }

    /// A T3 base directory with a scratch root and one folder in it.
    fn fixture() -> Result<(tempfile::TempDir, PathBuf)> {
        let base = tempfile::tempdir()?;
        let folder = fs::canonicalize(base.path())?.join("scratch/folder");
        fs::create_dir_all(&folder)?;
        Ok((base, folder))
    }

    #[test]
    fn thread_links_put_parents_first_and_cap_the_list() -> Result<()> {
        let (base, folder) = fixture()?;
        fs::create_dir_all(base.path().join("userdata"))?;
        fs::write(base.path().join("userdata/environment-id"), "env-1\n")?;
        let mut parent = thread(&folder, "parent");
        parent["title"] = json!("Fix [the] build");
        parent["latestRunCompletedAt"] = json!("2026-01-03T00:00:00Z");
        let mut child = thread(&folder, "thread:subagent:1");
        child["title"] = json!("Child");
        child["latestRunCompletedAt"] = json!("2026-01-04T00:00:00Z");
        child["lineage"]["parentThreadId"] = json!("parent");
        let mut nested = thread(&folder.join("inner"), "nested");
        nested["title"] = json!("Nested");
        let elsewhere = thread(&folder.with_file_name("other"), "other");
        let live = shell(vec![child, parent, nested, elsewhere]);
        let state = State::new(base.path(), Some(vec![]), Some(live))?;
        assert_eq!(
            state.thread_links(&folder, 5),
            [
                "[Fix the build](t3-thread://v2/env-1/parent)",
                "[Nested](t3-thread://v2/env-1/nested)",
                "[Child](t3-thread://v2/env-1/thread:subagent:1)",
            ]
        );
        assert_eq!(state.thread_links(&folder, 1)[1], "2 more");
        Ok(())
    }

    #[test]
    fn offline_threads_come_from_the_database() -> Result<()> {
        let (base, folder) = fixture()?;
        let database = base.path().join("statev2.sqlite");
        let mut sql = String::from(
            "CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT, deleted_at TEXT,
               payload_json TEXT);
             CREATE TABLE orchestration_v2_projection_runs (thread_id TEXT, ordinal INTEGER,
               status TEXT, requested_at TEXT, completed_at TEXT, payload_json TEXT);
             CREATE TABLE orchestration_v2_projection_runtime_requests (runtime_request_id TEXT,
               thread_id TEXT, status TEXT);
             CREATE TABLE orchestration_v2_projection_messages (thread_id TEXT, role TEXT,
               created_at TEXT, updated_at TEXT);",
        );
        let ids = [
            "done",
            "running",
            "asking",
            "failed",
            "recovering",
            "deleted",
        ];
        for id in ids {
            let mut payload = thread(&folder.join(id), id);
            payload["title"] = json!(format!("Title {id}"));
            // The stored thread has none of the live fields.
            for key in [
                "status",
                "activeRunId",
                "activityRunStatus",
                "pendingRuntimeRequest",
                "pendingBackgroundTasks",
                "pendingGuestMessageCount",
                "lastErrorClass",
                "usageLimitResetAt",
                "latestUserMessageAt",
                "latestRunRequestedAt",
                "latestRunStartedAt",
                "latestRunCompletedAt",
            ] {
                payload.as_object_mut().unwrap().remove(key);
            }
            if id == "done" {
                // Stored before T3 had these fields.
                payload.as_object_mut().unwrap().remove("pinnedAt");
                payload.as_object_mut().unwrap().remove("unsettledAt");
            }
            if id == "recovering" {
                payload["limitRecovery"] = json!({"resetAt": "2026-01-06T00:00:00.000Z"});
            }
            let deleted = if id == "deleted" {
                "'2026-01-02'"
            } else {
                "NULL"
            };
            sql += &format!(
                "INSERT INTO orchestration_v2_projection_threads
                 VALUES ('{id}', {deleted}, '{payload}');
                 INSERT INTO orchestration_v2_projection_runs VALUES ('{id}', 1, 'completed',
                   '2026-01-01T01:00:00Z', '2026-01-01T02:00:00Z',
                   '{{\"startedAt\": \"2026-01-01T01:30:00Z\"}}');"
            );
        }
        sql += "INSERT INTO orchestration_v2_projection_runs VALUES ('running', 2, 'running',
                  '2026-01-01T03:00:00Z', NULL, '{}');
                INSERT INTO orchestration_v2_projection_runs VALUES ('failed', 2, 'failed',
                  '2026-01-03T00:00:00Z', '2026-01-03T00:01:00Z', '{}');
                INSERT INTO orchestration_v2_projection_runtime_requests
                  VALUES ('request', 'asking', 'pending');
                INSERT INTO orchestration_v2_projection_runtime_requests
                  VALUES ('old', 'done', 'resolved');
                INSERT INTO orchestration_v2_projection_messages
                  VALUES ('done', 'user', '2026-01-01T00:30:00Z', '2026-01-01T00:40:00Z');
                INSERT INTO orchestration_v2_projection_messages
                  VALUES ('done', 'assistant', '2026-01-04T00:00:00Z', NULL);";
        util::command_output(Command::new("sqlite3").arg(&database).arg(sql))?;

        let shell = offline_shell(&database)?.unwrap();
        let threads = &shell["threads"];
        assert_eq!(threads.as_array().unwrap().len(), 5);
        let done = threads
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "done")
            .unwrap();
        assert_eq!(done["title"], "Title done");
        assert_eq!(done["status"], "idle");
        assert_eq!(done["latestUserMessageAt"], "2026-01-01T00:40:00Z");
        assert_eq!(done["latestRunStartedAt"], "2026-01-01T01:30:00Z");
        assert_eq!(done["latestRunCompletedAt"], "2026-01-01T02:00:00Z");
        let catalog = ids[..5]
            .iter()
            .map(|id| bound(id, &folder.join(id)))
            .collect();
        let state = State::new(base.path(), Some(catalog), Some(shell))?;
        for id in ids[..5].iter() {
            let path = folder.join(id);
            fs::create_dir_all(&path)?;
            let kept = kept(state.check(&path, cutoff(), Kind::T3Scratch));
            assert_eq!(kept, *id != "done", "{id}");
        }
        Ok(())
    }

    #[test]
    fn every_live_and_archived_binding_must_be_eligible() -> Result<()> {
        let (base, folder) = fixture()?;
        let mut live = json!({
            "schemaVersion": 2,
            "threads": [thread(&folder, "a")],
            "archivedThreads": [thread(&folder, "b")],
        });
        let catalog = vec![bound("a", &folder), bound("b", &folder)];
        let state = State::new(base.path(), Some(catalog.clone()), Some(live.clone()))?;
        assert!(!kept(state.check(&folder, cutoff(), Kind::T3Scratch)));
        let mut scheduled = catalog.clone();
        scheduled.push(CatalogEntry::Schedule {
            id: "b".into(),
            description: "audit".into(),
        });
        let state = State::new(base.path(), Some(scheduled), Some(live.clone()))?;
        assert!(kept(state.check(&folder, cutoff(), Kind::T3Scratch)));
        live["archivedThreads"][0]["settledAt"] = Value::Null;
        live["archivedThreads"][0]["title"] = json!("review\nfork");
        let mut shared = catalog.clone();
        shared.push(bound("gone", &folder.join("missing")));
        shared.push(bound("a", &folder.join("old")));
        shared.push(CatalogEntry::Session {
            id: "busy".into(),
            path: folder.clone(),
        });
        for description in ["comments (webhook)", "follow-up (once, next 2026-12-19)"] {
            shared.push(CatalogEntry::Schedule {
                id: "a".into(),
                description: description.into(),
            });
        }
        let state = State::new(base.path(), Some(shared), Some(live.clone()))?;
        let reason = state
            .check(&folder, cutoff(), Kind::T3Scratch)
            .unwrap_err()
            .to_string();
        for expected in [
            "session busy",
            "thread gone has an unverifiable nested path",
            "thread a moved while T3 state was read",
            "comments (webhook)",
            "follow-up (once, next 2026-12-19)",
            "thread b (review fork): is not settled",
        ] {
            assert_eq!(reason.matches(expected).count(), 1, "{reason}");
        }
        let state = State::new(base.path(), Some(catalog), Some(live))?;
        assert!(kept(state.check(&folder, cutoff(), Kind::T3Scratch)));
        Ok(())
    }

    #[test]
    fn multi_repo_workspace_waits_for_each_nested_owner() -> Result<()> {
        let (base, folder) = fixture()?;
        let one = folder.join("mightyminions/main");
        let two = folder.join("voxride-dashboard");
        fs::create_dir_all(&one)?;
        fs::create_dir_all(&two)?;
        let mut a = thread(&one, "a");
        a["branch"] = json!("t3/experiment");
        let mut b = thread(&two, "b");
        let catalog = vec![bound("a", &one), bound("b", &two)];
        let state = State::new(
            base.path(),
            Some(catalog.clone()),
            Some(shell(vec![a.clone(), b.clone()])),
        )?;
        state.check(&folder, cutoff(), Kind::T3Worktree)?;
        state.check(&folder, cutoff(), Kind::TaskScratch)?;
        assert!(kept(state.check(&folder, cutoff(), Kind::T3Scratch)));
        a["settledAt"] = Value::Null;
        b["status"] = json!("running");
        let state = State::new(base.path(), Some(catalog), Some(shell(vec![a.clone(), b])))?;
        let result = state.check(&folder, cutoff(), Kind::T3Worktree);
        assert_eq!(
            format!("{:#}", result.as_ref().unwrap_err()),
            "thread b: is running or has pending work; thread a: is not settled"
        );
        assert!(kept(result));
        assert!(kept(state.check(&folder, cutoff(), Kind::TaskScratch)));

        // A catalog path disagrees with a live binding. Keep both possible
        // workspaces until the next consistent read.
        a["settledAt"] = json!("2026-01-02T00:00:00Z");
        let state = State::new(
            base.path(),
            Some(vec![bound("a", &two)]),
            Some(shell(vec![a])),
        )?;
        assert!(kept(state.check(&folder, cutoff(), Kind::T3Worktree)));
        Ok(())
    }

    #[test]
    fn keeps_unknown_aliased_and_unverifiable_workspaces() -> Result<()> {
        let (base, folder) = fixture()?;
        let alias = folder.with_file_name("alias");
        symlink(&folder, &alias)?;
        let threads = vec![thread(&folder, "a"), thread(&alias, "b")];
        let state = State::new(base.path(), Some(vec![]), Some(shell(threads)))?;
        assert!(kept(state.check(&folder, cutoff(), Kind::T3Scratch)));
        let unknown = folder.with_file_name("unknown");
        // A folder no thread uses is left to the files' age and Git checks.
        state.check(&unknown, cutoff(), Kind::T3Scratch)?;
        state.check(&unknown, cutoff(), Kind::T3Worktree)?;
        // With T3 stopped, a bound folder cannot be checked.
        let offline = State::new(base.path(), Some(vec![bound("a", &folder)]), None)?;
        assert!(kept(offline.check(&folder, cutoff(), Kind::T3Worktree)));
        // Without T3's database no binding can be ruled out, even with T3 running.
        let missing = State::new(base.path(), None, Some(shell(vec![])))?;
        assert!(kept(missing.check(&unknown, cutoff(), Kind::T3Worktree)));
        assert!(State::new(base.path(), Some(vec![]), Some(json!({"schemaVersion": 2}))).is_err());
        Ok(())
    }

    #[test]
    fn protects_catalog_only_threads_projects_and_sessions() -> Result<()> {
        let (base, folder) = fixture()?;
        let live = shell(vec![thread(&folder, "a")]);
        let future = folder.join("not-created");
        // A thread the shell no longer lists leaves only the files' age.
        let catalog = vec![bound("a", &folder), bound("deleted", &folder)];
        let state = State::new(base.path(), Some(catalog.clone()), Some(live.clone()))?;
        state.check(&folder, cutoff(), Kind::T3Scratch)?;
        let mut scheduled = catalog;
        scheduled.push(CatalogEntry::Schedule {
            id: "deleted".into(),
            description: "review".into(),
        });
        let state = State::new(base.path(), Some(scheduled), Some(live.clone()))?;
        assert!(kept(state.check(&folder, cutoff(), Kind::T3Scratch)));
        for entry in [
            bound("missing-child", &future),
            CatalogEntry::Project {
                path: future.clone(),
            },
            CatalogEntry::Session {
                id: "session".into(),
                path: future.clone(),
            },
        ] {
            let catalog = vec![bound("a", &folder), entry];
            let state = State::new(base.path(), Some(catalog), Some(live.clone()))?;
            assert!(kept(state.check(&folder, cutoff(), Kind::T3Scratch)));
        }
        // The scratch root itself is T3's "No project" project.
        let root = CatalogEntry::Project {
            path: folder.parent().unwrap().into(),
        };
        let state = State::new(
            base.path(),
            Some(vec![bound("a", &folder), root]),
            Some(live),
        )?;
        assert!(!kept(state.check(&folder, cutoff(), Kind::T3Scratch)));
        Ok(())
    }

    #[test]
    fn ready_shared_codex_cwd_only_counts_when_a_runtime_can_use_it() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = directory.path().join("state.sqlite");
        let sql = |statement: &str| {
            util::command_output(Command::new("sqlite3").arg(&database).arg(statement)).map(drop)
        };
        sql(
            "CREATE TABLE orchestration_v2_projection_threads (thread_id, deleted_at, payload_json);
            CREATE TABLE scheduled_tasks (thread_id, enabled, schedule_json, next_run_at, last_run_status, title);
            CREATE TABLE projection_projects (workspace_root, deleted_at);
            CREATE TABLE orchestration_v2_projection_provider_sessions
              (provider_session_id, thread_id, driver, provider_instance_id, status, payload_json);
            CREATE TABLE orchestration_v2_projection_provider_session_bindings (provider_session_id, thread_id);
            CREATE TABLE provider_session_runtime (thread_id, provider_instance_id);
            INSERT INTO orchestration_v2_projection_provider_sessions VALUES
              ('provider-session:provider-instance:codex:shared', 'last', 'codex', 'codex', 'ready', '{\"cwd\":\"/old\"}'),
              ('single', 'other', 'codex', 'codex', 'ready', '{\"cwd\":\"/specific\"}'),
              ('provider-session:provider-instance:codex-2:shared', 'active', 'codex', 'codex-2', 'running', '{\"cwd\":\"/running\"}');
            INSERT INTO orchestration_v2_projection_provider_session_bindings VALUES
              ('provider-session:provider-instance:codex:shared', 'bound');",
        )?;
        let paths = || -> Result<Vec<PathBuf>> {
            Ok(read_catalog(&database)?
                .unwrap()
                .into_iter()
                .filter_map(|entry| match entry {
                    CatalogEntry::Session { path, .. } => Some(path),
                    _ => None,
                })
                .collect())
        };
        assert_eq!(paths()?, [Path::new("/specific"), Path::new("/running")]);
        sql("INSERT INTO provider_session_runtime VALUES ('bound', NULL);")?;
        assert!(paths()?.contains(&PathBuf::from("/old")));
        Ok(())
    }

    #[test]
    fn keeps_recent_or_protected_threads_and_rejects_unknown_shapes() {
        let entry = thread(Path::new("/scratch/folder"), "id");
        let threads = BTreeMap::new();
        assert!(!kept(check_thread(&threads, &entry, cutoff())));
        for (key, value) in [
            ("settledAt", Value::Null),
            ("settledAt", json!("2026-01-05T00:00:00Z")),
            ("latestRunCompletedAt", json!("2026-01-06T00:00:00Z")),
            ("unsettledAt", json!("2026-01-03T00:00:00Z")),
            ("pinnedAt", json!("2026-01-01T00:00:00Z")),
            ("snoozedUntil", json!("2026-01-09T00:00:00Z")),
            ("settledOverride", json!("active")),
            ("activeRunId", json!("active")),
            ("pendingBackgroundTasks", json!([{}])),
            ("pendingGuestMessageCount", json!(1)),
            ("pendingRuntimeRequest", json!({})),
            ("status", json!("queued")),
        ] {
            let mut entry = entry.clone();
            entry[key] = value;
            assert!(
                kept(check_thread(&threads, &entry, cutoff())),
                "removable with {key}"
            );
        }
        // A usage limit that reset within the retention period may still resume.
        let mut limited = entry.clone();
        limited["status"] = json!("failed");
        limited["lastErrorClass"] = json!("usage_limit");
        limited["usageLimitResetAt"] = json!("2026-01-06T00:00:00Z");
        assert!(kept(check_thread(&threads, &limited, cutoff())));
        limited["usageLimitResetAt"] = json!("2026-01-02T00:00:00Z");
        assert!(!kept(check_thread(&threads, &limited, cutoff())));
        for (key, value) in [
            ("status", json!("new-server-status")),
            ("settledOverride", json!("new-override")),
            ("settledAt", json!("unknown")),
        ] {
            let mut entry = entry.clone();
            entry[key] = value;
            assert!(
                check_thread(&threads, &entry, cutoff())
                    .is_err_and(|error| error.downcast_ref::<Kept>().is_none())
            );
        }
        let mut entry = entry;
        entry.as_object_mut().unwrap().remove("activeRunId");
        assert!(check_thread(&threads, &entry, cutoff()).is_err());
    }

    #[test]
    fn groups_unsettled_side_chats_but_reports_independent_holds() -> Result<()> {
        let (base, folder) = fixture()?;
        let mut parent = thread(&folder, "parent");
        parent["settledAt"] = Value::Null;
        parent["snoozedUntil"] = json!("9999-12-31T23:59:59Z");
        let chat = |id| {
            let mut t = thread(&folder, id);
            t["lineage"] = json!({"parentThreadId":"parent", "relationshipToParent":"fork",
                "rootThreadId":"parent", "sideChat":true});
            t["settledAt"] = Value::Null;
            t
        };
        let mut busy = chat("busy");
        busy["status"] = json!("running");
        let mut pinned = chat("pinned");
        pinned["pinnedAt"] = json!("2026-01-02T00:00:00Z");
        let live = shell(vec![parent, chat("first"), chat("second"), busy, pinned]);
        let state = State::new(base.path(), Some(vec![]), Some(live))?;
        let reason = decide_once(state.check(&folder, cutoff(), Kind::T3Worktree))?
            .unwrap_err()
            .reason;
        assert!(
            reason.contains("thread parent: is snoozed (2 side chats)"),
            "{reason}"
        );
        assert!(
            reason.contains("thread busy: is running")
                && reason.contains("thread pinned: is pinned")
        );
        assert!(!reason.contains(UNSETTLED));
        Ok(())
    }

    #[test]
    fn only_idle_side_chats_in_the_same_checkout_follow_settlement() -> Result<()> {
        let (base, folder) = fixture()?;
        let parent = thread(&folder, "parent");
        let mut chat = thread(&folder, "chat");
        chat["lineage"] = json!({
            "parentThreadId": "parent", "relationshipToParent": "fork",
            "rootThreadId": "parent", "sideChat": true,
        });
        chat["settledAt"] = Value::Null;
        chat["unsettledAt"] = json!("2026-01-01T10:00:00Z");
        let check = |parent: Value, chat: Value| {
            let live = shell(vec![parent, chat]);
            let state = State::new(base.path(), Some(vec![]), Some(live))?;
            state.check(&folder, cutoff(), Kind::T3Worktree)
        };
        check(parent.clone(), chat.clone())?;
        for (key, value) in [
            ("status", json!("running")),
            ("pendingRuntimeRequest", json!({})),
            ("pinnedAt", json!("2026-01-01T10:00:00Z")),
            ("settledOverride", json!("active")),
            ("latestRunCompletedAt", json!("2026-01-06T00:00:00Z")),
            ("unsettledAt", json!("2026-01-03T00:00:00Z")),
            ("projectId", json!("another")),
        ] {
            let mut changed = chat.clone();
            changed[key] = value;
            assert!(kept(check(parent.clone(), changed)), "{key}");
        }
        let mut moved = parent.clone();
        moved["worktreePath"] = json!(folder.with_file_name("other"));
        assert!(kept(check(moved, chat.clone())));
        chat["lineage"]["sideChat"] = json!(false);
        assert!(kept(check(parent, chat)));
        Ok(())
    }

    #[test]
    fn a_moved_thread_releases_its_workspace() -> Result<()> {
        let (base, folder) = fixture()?;
        let mut moved = thread(&folder, "moved");
        moved["settledAt"] = Value::Null;
        moved["updatedAt"] = json!("2026-01-03T00:00:00Z");
        moved["handoff"] = json!({"state": "departed", "label": "main"});
        // What the old copy last recorded no longer applies to it.
        moved["status"] = json!("failed");
        moved["settledOverride"] = json!("active");
        moved["lastErrorClass"] = json!("usage_limit");
        moved["usageLimitResetAt"] = json!("2026-01-06T00:00:00Z");
        let mut child = thread(&folder, "child");
        child["settledAt"] = Value::Null;
        child["lineage"] = json!({
            "parentThreadId": "moved", "relationshipToParent": "subagent", "rootThreadId": "moved",
        });
        let check = |moved: &Value| {
            let live = shell(vec![moved.clone(), child.clone()]);
            State::new(base.path(), Some(vec![]), Some(live))?.check(
                &folder,
                cutoff(),
                Kind::T3Worktree,
            )
        };
        check(&moved)?;
        for (key, value) in [
            ("handoff", Value::Null),
            ("handoff", json!({"state": "pending"})),
            ("handoff", json!({"state": "failed"})),
            ("handoff", json!({"state": "departing"})),
            ("updatedAt", json!("2026-01-06T00:00:00Z")),
            ("latestRunCompletedAt", json!("2026-01-06T00:00:00Z")),
            ("pinnedAt", json!("2026-01-01T00:00:00Z")),
        ] {
            let mut changed = moved.clone();
            changed[key] = value;
            assert!(kept(check(&changed)), "removable with {key}");
        }
        // A move in progress needs the workspace even if the thread had settled.
        let mut leaving = thread(&folder, "moved");
        leaving["handoff"] = json!({"state": "departing"});
        assert!(kept(check(&leaving)));
        moved["handoff"] = json!({"state": "new-state"});
        assert!(check(&moved).is_err_and(|error| error.downcast_ref::<Kept>().is_none()));
        Ok(())
    }

    #[test]
    fn subagents_inherit_an_idle_parents_settlement() {
        let path = Path::new("/worktrees/project/shared");
        let parent = thread(path, "parent");
        let mut child = thread(path, "child");
        child["settledAt"] = Value::Null;
        child["lineage"] = json!({
            "parentThreadId": "parent", "relationshipToParent": "subagent", "rootThreadId": "parent",
        });
        let mut threads = BTreeMap::from([
            ("parent".to_owned(), parent.clone()),
            ("child".to_owned(), child.clone()),
        ]);
        assert!(!kept(check_thread(&threads, &child, cutoff())));
        let mut fork = child.clone();
        fork["lineage"]["relationshipToParent"] = json!("fork");
        assert!(kept(check_thread(&threads, &fork, cutoff())));
        threads.get_mut("parent").unwrap()["status"] = json!("running");
        assert!(kept(check_thread(&threads, &child, cutoff())));
    }
}
