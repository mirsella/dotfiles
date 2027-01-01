use super::*;

/// Discover the removal units without loading session, process, or owner state.
pub(super) fn discover(home: &Path) -> (Vec<Candidate>, Vec<String>) {
    let t3 = home.join(".t3");
    let mut lists = vec![
        (
            "task scratch",
            worktree_prune::folder_candidates(Kind::TaskScratch, &home.join("dev/scratch"), 1),
        ),
        (
            "OpenCode worktrees",
            worktree_prune::folder_candidates(
                Kind::OpenCode,
                &home.join(".local/share/opencode/worktree"),
                2,
            ),
        ),
        (
            "~/dev worktrees",
            worktree_prune::dev_candidates(&home.join("dev")),
        ),
    ];
    if !matches!(Sources::t3_present(&t3), Ok(false)) {
        lists.push((
            "T3 scratch",
            worktree_prune::folder_candidates(Kind::T3Scratch, &t3.join("scratch"), 1),
        ));
        lists.push((
            "T3 worktrees",
            worktree_prune::folder_candidates(
                Kind::T3Worktree,
                &home.join(worktree_prune::T3_WORKTREES),
                2,
            ),
        ));
    }
    let (mut candidates, mut failures) = (Vec::new(), Vec::new());
    for (label, list) in lists {
        match list {
            Ok(found) => candidates.extend(found),
            Err(error) => failures.push(format!("{label}: {error:#}")),
        }
    }
    (candidates, failures)
}

/// Check every candidate (only those in `only`, when given), recheck what
/// passes against fresh owner state and remove it.
pub(super) fn cleanup(
    home: &Path,
    cutoff: SystemTime,
    keeps: &Keeps,
    only: Option<&BTreeMap<PathBuf, (u64, u64)>>,
    dry_run: bool,
    t3_offline: bool,
    blocked: &mut Vec<Blocked>,
) -> (Sources, Result<()>) {
    let now = SystemTime::now();
    let mut sources = Sources::list(home, t3_offline);
    let held = keeps.holds(&sources.candidates, now);
    if let Some(only) = only {
        sources
            .candidates
            .retain(|candidate| only.contains_key(&candidate.path));
    }
    // Only the timer may repair scratch repositories. Manual cleanup must
    // match its read-only preview and the identities the user confirmed.
    let first = sources.first_pass(cutoff, &held, !dry_run && only.is_none());
    if !dry_run && first.iter().any(|decision| matches!(decision, Ok(Ok(_)))) {
        sources.refresh();
    }
    let candidates = std::mem::take(&mut sources.candidates);
    let mut reports = BTreeMap::new();
    let mut watched = Vec::new();
    let bundles = salvage::bundles(home);
    let index = state_dir(home).join("saved.json");
    let checkouts = worktree_prune::dev_checkouts(&home.join("dev")).unwrap_or_else(|error| {
        // Saves then carry their full history, which only costs space.
        eprintln!("Saving full repositories: {error:#}");
        Vec::new()
    });
    worktree_prune::confirm(
        &candidates,
        first,
        cutoff,
        &|candidate, cutoff| {
            let checked = sources.check(candidate, cutoff)?;
            if only.is_some_and(|paths| paths[&candidate.path] != checked.identity()) {
                return Err(worktree_prune::keep("replaced after preview"));
            }
            Ok(checked)
        },
        dry_run,
        &mut reports,
        &|path| salvage::Store {
            bundles: &bundles,
            note: sources.note(path),
            index: &index,
            checkouts: &checkouts,
        },
        &mut watched,
    );
    sources.candidates = candidates;
    let mut failures = std::mem::take(&mut sources.failures);
    if !dry_run && let Err(error) = upkeep(home, watched) {
        failures.push(format!("saved work: {error:#}"));
    }
    if !dry_run
        && let Err(error) =
            worktree_prune::tidy_opencode(&home.join(".local/share/opencode/worktree"))
    {
        failures.push(format!("OpenCode worktrees: {error:#}"));
    }
    for (kind, report) in reports {
        if let Err(error) = report.finish(kind.plural(), dry_run, blocked) {
            failures.push(format!("{error:#}"));
        }
    }
    let result = if failures.is_empty() {
        Ok(())
    } else {
        Err(anyhow::anyhow!("{}", failures.join("\n")))
    };
    (sources, result)
}

/// Record which branches to watch, drop saved work
/// past its time, and delete watched branches the default branch contains.
pub(super) fn upkeep(home: &Path, removed: Vec<Watched>) -> Result<()> {
    let now = salvage::now();
    let (saved_file, branches_file) = (
        state_dir(home).join("saved.json"),
        state_dir(home).join("branches.json"),
    );
    let saved: Vec<Saved> = load_json(&saved_file)?;
    let mut watched: Vec<Watched> = load_json(&branches_file)?;
    watched.extend(removed);
    store_json(&saved_file, &salvage::expire(saved, now))?;
    store_json(&branches_file, &salvage::prune_branches(watched, now))
}

/// How the first check's verdict turns into a status, with what removing
/// it saves and whether its owner has settled. A waiting workspace is checked
/// again as if idle long enough, for an estimate.
pub(super) fn classify(
    sources: &Sources,
    candidate: &Candidate,
    first: &Decision<Fingerprint>,
    held: bool,
    now: SystemTime,
) -> Row {
    let row = |when, checked: Option<&Fingerprint>, owner_settled: bool| Row {
        what: What::Workspace(candidate.kind),
        path: candidate.path.clone(),
        device: candidate.device,
        identity: checked.map(Fingerprint::identity),
        when,
        size: None,
        eligible_at: None,
        file_activity: checked.and_then(|check| check.file_activity),
        settled: checked.is_some() || owner_settled,
        branch: branch(&candidate.path),
        plan: checked.and_then(Fingerprint::plan),
    };
    let settled = || sources.check_owner(candidate, now, true).is_ok();
    let blocked = |found: &Kept, idle| {
        let when = if idle {
            When::Blocked(found.reason.clone())
        } else {
            When::Later {
                blocker: Some(found.reason.clone()),
            }
        };
        Row {
            file_activity: found.file_activity,
            ..row(when, None, settled())
        }
    };
    match first {
        Ok(Ok(checked)) => row(When::Now, Some(checked), false),
        Ok(Err(found)) if found.blocker => blocked(found, true),
        Ok(Err(found)) if held => row(When::Waiting(found.reason.clone()), None, false),
        Ok(Err(_)) => match decide_once(sources.check(candidate, now)) {
            Ok(Ok(checked)) => row(When::Later { blocker: None }, Some(&checked), false),
            Ok(Err(found)) if found.blocker => blocked(&found, false),
            Ok(Err(found)) => row(When::Waiting(found.reason), None, settled()),
            Err(error) => row(When::Failed(format!("{error:#}")), None, false),
        },
        Err(error) => row(When::Failed(format!("{error:#}")), None, false),
    }
}

/// When a workspace goes: `retention` after the later of its files' and its
/// owner's last activity.
pub(super) fn eligible_at(
    retention: Duration,
    owner: Option<SystemTime>,
    files: Option<SystemTime>,
    now: SystemTime,
) -> SystemTime {
    files.unwrap_or(now).max(owner.unwrap_or(UNIX_EPOCH)) + retention
}

/// Sizes from earlier runs, valid while a workspace's activity signal holds.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Sizes(BTreeMap<PathBuf, (String, u64)>);

/// Estimate when each workspace that waits only on idleness goes, and
/// measure sizes. Estimates use cheap signs: the owner's last activity, Git's
/// files and the workspace's own time, or the newest change a check's walk
/// found. A size is reused while those signs hold; a busy owner moves them.
/// Waiting workspaces are not walked just for their size: the busy ones hold
/// the largest build outputs.
pub(super) fn measure(
    rows: &mut [Row],
    cutoff: SystemTime,
    now: SystemTime,
    activity: &[(PathBuf, SystemTime)],
    dir: &Path,
) {
    let file = dir.join("sizes.json");
    // A damaged cache only costs a rescan.
    let cached: Sizes = load_json(&file).unwrap_or_default();
    let mut sizes = Sizes::default();
    let nanos = |time: Option<SystemTime>| {
        time.and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_nanos())
    };
    let retention = now.duration_since(cutoff).unwrap_or_default();
    let mut walks = Vec::new();
    for (index, row) in rows.iter_mut().enumerate() {
        if matches!(row.when, When::Failed(_)) {
            continue;
        }
        let scan = tree_scan::remembered(&row.path);
        // Removals change a workspace's size, though they are not activity.
        let own = row
            .path
            .symlink_metadata()
            .and_then(|info| info.modified())
            .ok();
        let added = tree_scan::last_change(&row.path).ok();
        let git = row
            .what
            .linked()
            .then(|| worktree_prune::git_activity(&row.path))
            .flatten()
            .map(|(time, _)| time);
        let owner = activity
            .iter()
            .filter(|(path, _)| path.starts_with(&row.path))
            .map(|(_, time)| *time)
            .max();
        if row.settled && matches!(row.when, When::Now | When::Later { .. } | When::Blocked(_)) {
            let newest = scan.as_ref().map(|scan| scan.newest);
            let files = [newest, added, git, row.file_activity]
                .into_iter()
                .flatten()
                .max();
            row.eligible_at = Some(eligible_at(retention, owner, files, now));
        }
        let signal = format!("{}:{}:{}", nanos(own), nanos(git), nanos(owner));
        row.size = scan.and_then(|scan| scan.size).or_else(|| {
            cached
                .0
                .get(&row.path)
                .filter(|(known, _)| *known == signal)
                .map(|(_, size)| *size)
        });
        match row.size {
            Some(size) => {
                sizes.0.insert(row.path.clone(), (signal, size));
            }
            None if !matches!(row.when, When::Waiting(_)) => walks.push((index, signal)),
            None => {}
        }
    }
    let measured = tree_scan::parallel(&walks, |(index, _)| {
        let row = &rows[*index];
        let own_git = row.what.linked().then(|| row.path.join(".git"));
        tree_scan::complete(&row.path, row.device, own_git.as_deref(), true)
            .ok()
            .and_then(|scan| scan.size)
    });
    for ((index, signal), size) in walks.into_iter().zip(measured) {
        if let Some(size) = size {
            rows[index].size = Some(size);
            sizes.0.insert(rows[index].path.clone(), (signal, size));
        }
    }
    if let Err(error) = store_json(&file, &sizes) {
        eprintln!("warning: could not cache sizes: {error:#}");
    }
}

/// The branch a checkout or worktree has checked out, read from its HEAD.
pub(super) fn branch(path: &Path) -> Option<String> {
    let dot_git = path.join(".git");
    let git_dir = match fs::symlink_metadata(&dot_git).ok()? {
        info if info.is_dir() => dot_git,
        info if info.is_file() => {
            let text = fs::read_to_string(&dot_git).ok()?;
            let dir = Path::new(text.trim().strip_prefix("gitdir:")?.trim());
            path.join(dir)
        }
        _ => return None,
    };
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    Some(match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => branch.to_owned(),
        None => format!("detached {}", head.get(..8).unwrap_or(head)),
    })
}

pub(super) type Loading = std::thread::JoinHandle<Result<t3_cleanup::State>>;

/// Every candidate, and the owner state that guards them.
pub(crate) struct Sources {
    pub(super) t3_base: PathBuf,
    pub(super) database: PathBuf,
    /// T3's state reads in the background: it waits on T3's server.
    pub(super) loading: Option<Loading>,
    pub(super) t3: Option<t3_cleanup::State>,
    pub(super) t3_error: Option<String>,
    pub(super) t3_offline: bool,
    pub(super) sessions: std::result::Result<Vec<(PathBuf, SystemTime)>, String>,
    pub(super) candidates: Vec<Candidate>,
    pub(super) failures: Vec<String>,
    /// Owner-free checks of linked worktrees, run while T3's state loads.
    pub(super) prechecked: std::sync::Mutex<HashMap<PathBuf, (SystemTime, Precheck)>>,
}

impl Sources {
    /// List every candidate while T3's state starts loading. With
    /// `t3_offline`, a stopped T3 server's threads come from its database.
    pub(crate) fn list(home: &Path, t3_offline: bool) -> Self {
        let base = home.join(".t3");
        let (loading, t3_error) = match Self::t3_present(&base) {
            Ok(false) => (None, None),
            Ok(true) => {
                let base = base.clone();
                (
                    Some(std::thread::spawn(move || {
                        t3_cleanup::State::read(&base, t3_offline)
                    })),
                    None,
                )
            }
            Err(error) => (None, Some(format!("{error:#}"))),
        };
        let database = home.join(".local/share/opencode/opencode.db");
        let sessions =
            worktree_prune::session_activity(&database).map_err(|error| format!("{error:#}"));
        let (mut candidates, failures) = discover(home);
        // Candidates that need T3 state last, so `first_pass` checks the rest while it loads.
        candidates.sort_by_key(|candidate| candidate.kind.needs_t3());
        Self {
            t3_base: base,
            sessions,
            database,
            loading,
            t3: None,
            t3_error,
            t3_offline,
            candidates,
            failures,
            prechecked: Default::default(),
        }
    }

    pub(super) fn t3_present(base: &Path) -> Result<bool> {
        match base.symlink_metadata() {
            Ok(entry) => {
                // Predator's Home Manager marker prevents T3 SSH installation.
                // Other non-directory entries still block ownership checks.
                let target = base.metadata()?;
                let disabled = include_bytes!("t3-disabled.txt");
                if entry.is_symlink()
                    && target.is_file()
                    && target.len() == disabled.len() as u64
                    && fs::read(base)? == disabled
                {
                    return Ok(false);
                }
                ensure!(target.is_dir(), "{} is not a directory", base.display());
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| format!("inspect {}", base.display())),
        }
    }

    /// Check every candidate once, in parallel, sharing scans. Candidates that
    /// need no T3 state go first, then the owner-free part of the rest runs
    /// while it loads: Git's verdict, but no tree walk.
    pub(crate) fn first_pass(
        &mut self,
        cutoff: SystemTime,
        held: &(dyn Fn(&Path) -> Option<String> + Sync),
        repair: bool,
    ) -> Vec<Decision<Fingerprint>> {
        let _memory = tree_scan::remember();
        // `list` orders the candidates that need T3 state last.
        let split = self
            .candidates
            .partition_point(|candidate| !candidate.kind.needs_t3());
        let mut decisions = {
            let this = &*self;
            let (early, late) = this.candidates.split_at(split);
            let decisions =
                worktree_prune::first_pass(early, cutoff, held, &|candidate, cutoff| {
                    this.inspect(candidate, cutoff, repair)
                });
            let prechecks = tree_scan::parallel(late, |candidate| {
                if held(&candidate.path).is_some() {
                    return None;
                }
                let linked = candidate.kind.linked();
                let precheck = linked
                    .then(|| worktree_prune::precheck_worktree(&candidate.path, cutoff).ok())
                    .flatten();
                // Walk ahead only what nothing but its owner can still keep.
                let idle = match &precheck {
                    Some(precheck) => precheck.idle_and_clean(),
                    None => {
                        !linked
                            && tree_scan::last_change(&candidate.path)
                                .is_ok_and(|time| time < cutoff)
                    }
                };
                if idle {
                    let own_git = linked.then(|| candidate.path.join(".git"));
                    let _ = tree_scan::complete(
                        &candidate.path,
                        candidate.device,
                        own_git.as_deref(),
                        false,
                    );
                }
                precheck.map(|precheck| (cutoff, precheck))
            });
            this.prechecked.lock().expect("prechecks poisoned").extend(
                late.iter()
                    .zip(prechecks)
                    .filter_map(|(candidate, precheck)| Some((candidate.path.clone(), precheck?))),
            );
            decisions
        };
        self.join_t3();
        if let Some(error) = &self.t3_error {
            // Keep everything T3 might use when its state cannot be read.
            self.failures.push(format!("T3 state: {error}"));
            decisions.extend(self.candidates[split..].iter().map(|candidate| {
                Ok(Err(Kept {
                    reason: held(&candidate.path)
                        .unwrap_or_else(|| "T3's state is unreadable".into()),
                    blocker: false,
                    dependency: None,
                    file_activity: None,
                }))
            }));
        } else {
            let this = &*self;
            decisions.extend(worktree_prune::first_pass(
                &this.candidates[split..],
                cutoff,
                held,
                &|candidate, cutoff| this.inspect(candidate, cutoff, repair),
            ));
        }
        decisions
    }

    /// Wait for T3's state; `t3_error` then says whether it loaded.
    pub(super) fn join_t3(&mut self) {
        if let Some(loading) = self.loading.take() {
            match loading.join() {
                Ok(Ok(state)) => self.t3 = Some(state),
                Ok(Err(error)) => self.t3_error = Some(format!("{error:#}")),
                Err(_) => self.t3_error = Some("reading T3 state panicked".into()),
            }
        }
    }

    /// Every check of one candidate against `cutoff`.
    pub(crate) fn check(&self, candidate: &Candidate, cutoff: SystemTime) -> Result<Fingerprint> {
        self.inspect(candidate, cutoff, false)
    }

    fn inspect(
        &self,
        candidate: &Candidate,
        cutoff: SystemTime,
        repair: bool,
    ) -> Result<Fingerprint> {
        let Candidate {
            kind, path, device, ..
        } = candidate;
        let checked = match kind {
            Kind::TaskScratch | Kind::T3Scratch => {
                self.check_owner(candidate, cutoff, true)?;
                if *kind == Kind::TaskScratch {
                    self.check_sessions(path, cutoff)?;
                }
                worktree_prune::inspect_scratch(path, *device, cutoff, repair)?
            }
            Kind::T3Worktree | Kind::OpenCode | Kind::Dev => {
                // A precheck holds only for the cutoff it was made against.
                let precheck = self
                    .prechecked
                    .lock()
                    .expect("prechecks poisoned")
                    .remove(path)
                    .filter(|(at, _)| *at == cutoff)
                    .map(|(_, precheck)| precheck);
                let checked = worktree_prune::check_worktree(
                    path,
                    *device,
                    cutoff,
                    || {
                        self.check_sessions(path, cutoff)?;
                        self.check_owner(candidate, cutoff, true)
                    },
                    precheck,
                )?;
                // One repository lists it while its Git link names another.
                if *kind == Kind::Dev && checked.lost_registration() {
                    return Err(worktree_prune::blocked(
                        "the repository its .git file names no longer registers it",
                    ));
                }
                checked
            }
        };
        checked.check_recovery()
    }

    pub(super) fn check_sessions(&self, path: &Path, cutoff: SystemTime) -> Result<()> {
        // A recent OpenCode session keeps the workspace, but its timestamp
        // alone cannot establish that an owner has settled.
        let sessions = self
            .sessions
            .as_ref()
            .map_err(|error| anyhow::anyhow!("read OpenCode sessions: {error}"))?;
        worktree_prune::check_sessions(sessions, path, cutoff)
    }

    /// Keep a workspace its T3 owner still needs. With `settled`, the owner
    /// must also have settled; otherwise idle since `cutoff` is enough.
    pub(super) fn check_owner(
        &self,
        candidate: &Candidate,
        cutoff: SystemTime,
        settled: bool,
    ) -> Result<()> {
        let Candidate { kind, path, .. } = candidate;
        if !kind.needs_t3() {
            return Ok(());
        }
        if let Some(error) = &self.t3_error {
            bail!("T3 state is unreadable: {error}");
        }
        match (&self.t3, kind) {
            (Some(state), _) if settled => state.check(path, cutoff.into(), *kind),
            (Some(state), _) => state.idle(path, cutoff.into(), *kind),
            (None, Kind::TaskScratch | Kind::Dev) => Ok(()),
            (None, _) => bail!("T3 state was not read"),
        }
    }

    /// Re-read owner state right before removals.
    pub(crate) fn refresh(&mut self) {
        self.sessions =
            worktree_prune::session_activity(&self.database).map_err(|error| format!("{error:#}"));
        let refreshed = match &mut self.t3 {
            Some(state) => state.refresh(),
            None if self.t3_error.is_none() => {
                Self::t3_present(&self.t3_base).and_then(|present| {
                    if present {
                        self.t3 = Some(t3_cleanup::State::read(&self.t3_base, self.t3_offline)?);
                    }
                    Ok(())
                })
            }
            None => Ok(()),
        };
        if let Err(error) = refreshed {
            self.t3 = None;
            self.t3_error = Some(format!("{error:#}"));
        }
    }

    /// When owners last used each workspace, for estimates.
    pub(super) fn activity(&self) -> Vec<(PathBuf, SystemTime)> {
        let mut activity = self
            .t3
            .as_ref()
            .map(t3_cleanup::State::activity)
            .unwrap_or_default();
        if let Ok(sessions) = &self.sessions {
            activity.extend(sessions.iter().cloned());
        }
        activity
    }

    /// What a saved WIP commit notes about its workspace: the T3 threads behind it.
    pub(super) fn note(&self, path: &Path) -> String {
        self.t3
            .as_ref()
            .map(|state| state.thread_links(path, THREAD_LINKS))
            .filter(|links| !links.is_empty())
            .map_or_else(String::new, |links| {
                format!("T3 threads: {}", links.join(", "))
            })
    }

    /// The T3 threads behind each blocked workspace that has any.
    pub(super) fn thread_links(&self, blocked: &[Blocked]) -> BTreeMap<PathBuf, Vec<String>> {
        let Some(state) = &self.t3 else {
            return BTreeMap::new();
        };
        blocked
            .iter()
            .map(|entry| {
                (
                    entry.path.clone(),
                    state.thread_links(&entry.path, THREAD_LINKS),
                )
            })
            .filter(|(_, links)| !links.is_empty())
            .collect()
    }
}

/// Classify every candidate against `cutoff`, sizes and estimates included.
pub(super) fn survey(
    home: &Path,
    cutoff: SystemTime,
    keeps: &Keeps,
    now: SystemTime,
    t3_offline: bool,
) -> Result<(Sources, Vec<Row>)> {
    // Checks, estimates and sizes share one scan per workspace.
    let _scans = tree_scan::remember();
    let mut sources = Sources::list(home, t3_offline);
    let held = keeps.holds(&sources.candidates, now);
    let first = sources.first_pass(cutoff, &held, false);
    let checked: Vec<_> = sources.candidates.iter().zip(&first).collect();
    let mut rows = tree_scan::parallel(&checked, |(candidate, decision)| {
        classify(
            &sources,
            candidate,
            decision,
            held(&candidate.path).is_some(),
            now,
        )
    });
    measure(
        &mut rows,
        cutoff,
        now,
        &sources.activity(),
        &state_dir(home),
    );
    for failure in &sources.failures {
        eprintln!("warning: {failure}");
    }
    Ok((sources, rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    pub(super) fn every_workspace_waits_the_same_retention_after_its_latest_activity() -> Result<()>
    {
        let now = SystemTime::now();
        let day = Duration::from_secs(86_400);
        let retention = now.duration_since(cutoff(now, RETENTION_DAYS)?)?;
        let files = Some(now - 4 * day);
        // Files idle 4 days are a day overdue.
        assert_eq!(eligible_at(retention, None, files, now), now - day);
        // Recent owner activity still holds the workspace for the retention.
        assert_eq!(
            eligible_at(retention, Some(now - 2 * day), files, now),
            now + day
        );
        Ok(())
    }
}
