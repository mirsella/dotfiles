use super::*;

/// When a workspace goes, as `status` sees it.
#[derive(Debug)]
pub(crate) enum When {
    /// It passes every check now.
    Now,
    /// It goes once idle long enough; `blocker` says what will hold it then.
    Later {
        blocker: Option<String>,
    },
    /// It is idle but holds work the cleanup will not lose.
    Blocked(String),
    /// Something uses or holds it; no estimate.
    Waiting(String),
    Failed(String),
}

/// What a row removes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum What {
    Workspace(Kind),
    /// A Cargo build directory inside a workspace.
    Build,
    /// Desktop Trash entries.
    Trash,
    /// Bun's leftover install staging files.
    Bun,
    /// Paru package archives a newer build superseded.
    Paru,
    /// A pnpm store for a version pnpm no longer uses.
    Pnpm,
    /// npm's download cache.
    Npm,
    /// Old folders in a primary checkout's `.scratch/`.
    Scratch,
    /// Nix build links in a primary checkout.
    NixLink,
}

impl What {
    pub(super) fn category(self) -> Category {
        match self {
            Self::Workspace(_) => Category::Workspaces,
            Self::Build => Category::Builds,
            Self::Trash => Category::Trash,
            Self::Bun | Self::Paru | Self::Pnpm | Self::Npm => Category::Caches,
            Self::Scratch | Self::NixLink => Category::Scratch,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Workspace(kind) => kind.label(),
            Self::Build => "build directory",
            Self::Trash => "trash",
            Self::Bun => "bun staging",
            Self::Paru => "paru archives",
            Self::Pnpm => "pnpm store",
            Self::Npm => "npm cache",
            Self::Scratch => "checkout scratch",
            Self::NixLink => "nix build links",
        }
    }

    /// The linked worktree kind, whose own Git files count as activity.
    pub(super) fn linked(self) -> bool {
        matches!(self, Self::Workspace(kind) if kind.linked())
    }

    fn count(self, count: usize) -> Option<String> {
        let (one, many) = match self {
            Self::Trash => ("entry", "entries"),
            Self::Bun => ("file", "files"),
            Self::Paru => ("archive", "archives"),
            Self::NixLink => ("link", "links"),
            _ => return None,
        };
        Some(format!("{count} {}", if count == 1 { one } else { many }))
    }
}

/// Something the Trash, cache or Nix link cleanup removes once it comes due.
pub(super) struct Item {
    pub(super) what: What,
    /// The Trash, cache or checkout folder it lives in; a row groups by it.
    pub(super) group: PathBuf,
    pub(super) eligible_at: SystemTime,
    pub(super) size: u64,
}

/// One row per group for what is due now, and one per day for the rest.
pub(super) fn item_rows(items: &[Item], now: SystemTime) -> Vec<Row> {
    let mut buckets: BTreeMap<_, (SystemTime, u64, usize)> = BTreeMap::new();
    for item in items {
        let day = (item.eligible_at > now)
            .then(|| DateTime::<Local>::from(item.eligible_at).date_naive());
        let bucket = buckets
            .entry((item.what, item.group.clone(), day))
            .or_insert((UNIX_EPOCH, 0, 0));
        bucket.0 = bucket.0.max(item.eligible_at);
        bucket.1 = bucket.1.saturating_add(item.size);
        bucket.2 += 1;
    }
    buckets
        .into_iter()
        .map(|((what, group, day), (eligible_at, size, count))| Row {
            what,
            path: group,
            device: 0,
            identity: None,
            when: match day {
                None => When::Now,
                Some(_) => When::Later { blocker: None },
            },
            // Nix frees what a link held back at its next collection.
            size: (what != What::NixLink).then_some(size),
            eligible_at: Some(eligible_at),
            file_activity: None,
            settled: false,
            branch: None,
            plan: what.count(count),
        })
        .collect()
}

/// For each Trash or cache folder, the latest eligibility the chosen rows
/// cover. Removal takes only items due by then, never ones added since.
pub(super) fn limits(rows: &[&Row]) -> BTreeMap<(What, PathBuf), SystemTime> {
    let mut limits = BTreeMap::new();
    for row in rows {
        if let Some(eligible_at) = row.eligible_at {
            let limit = limits
                .entry((row.what, row.path.clone()))
                .or_insert(eligible_at);
            *limit = (*limit).max(eligible_at);
        }
    }
    limits
}

pub(crate) struct Row {
    pub(super) what: What,
    pub(super) path: PathBuf,
    pub(super) device: u64,
    pub(super) identity: Option<(u64, u64)>,
    pub(super) when: When,
    pub(super) size: Option<u64>,
    pub(super) eligible_at: Option<SystemTime>,
    pub(super) file_activity: Option<SystemTime>,
    /// Its owner no longer holds it, so only idleness decides when it goes.
    pub(super) settled: bool,
    pub(super) branch: Option<String>,
    /// What removing it saves first.
    pub(super) plan: Option<String>,
}

pub(super) fn human_size(bytes: u64) -> String {
    let units = ["B", "K", "M", "G", "T"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes}B")
    } else {
        format!("{value:.1}{}", units[unit])
    }
}

pub(super) fn human_span(span: Duration) -> String {
    let minutes = span.as_secs().div_ceil(60);
    let (days, hours, minutes) = (minutes / 1_440, minutes / 60 % 24, minutes % 60);
    match (days, hours) {
        (0, 0) => format!("{minutes}m"),
        (0, _) => format!("{hours}h {minutes:02}m"),
        _ => format!("{days}d {hours}h"),
    }
}

pub(super) fn hour_start(time: SystemTime) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(unix(time) / 3_600 * 3_600)
}

/// Eligibility requires activity strictly older than the cutoff.
pub(super) fn next_run(after: SystemTime) -> SystemTime {
    hour_start(after) + Duration::from_secs(3_600)
}

pub(super) fn forecast(row: &Row, now: SystemTime) -> Option<SystemTime> {
    match row.when {
        When::Now => Some(next_run(now)),
        When::Later { blocker: None } => first_eligible_run(row, now),
        _ => None,
    }
}

pub(super) fn first_eligible_run(row: &Row, now: SystemTime) -> Option<SystemTime> {
    row.eligible_at.map(|time| next_run(time.max(now)))
}

pub(super) fn when_label(row: &Row, now: SystemTime) -> String {
    match &row.when {
        When::Now => "next run".into(),
        When::Later { blocker } => {
            let span =
                first_eligible_run(row, now).map(|due| due.duration_since(now).unwrap_or_default());
            match (blocker, span) {
                (None, Some(span)) => format!("in {}", human_span(span)),
                (None, None) => "next run".into(),
                (Some(_), Some(span)) => format!("held in {}", human_span(span)),
                (Some(_), None) => "blocked".into(),
            }
        }
        When::Blocked(_) => "blocked".into(),
        When::Waiting(_) => "waiting".into(),
        When::Failed(_) => "error".into(),
    }
}

/// Why a row stays, or what will hold it once due, with `home/` stripped.
pub(super) fn row_reason(row: &Row, home: &Path) -> Option<String> {
    let reason = match &row.when {
        When::Later {
            blocker: Some(reason),
        }
        | When::Blocked(reason)
        | When::Waiting(reason)
        | When::Failed(reason) => reason,
        _ => return None,
    };
    Some(reason.replace(&format!("{}/", home.display()), ""))
}

/// The rows as JSON for `sweep --json`: sizes in bytes, `due` as the
/// RFC 3339 time of the hourly run that removes it, when there is one.
/// `eligible_at` estimates when idleness suffices, even if a blocker remains.
pub(super) fn json_rows(rows: &[&Row], home: &Path, now: SystemTime) -> Value {
    let rows = rows
        .iter()
        .map(|row| {
            let state = match &row.when {
                When::Now => "due",
                When::Later { blocker: None } => "later",
                When::Later { blocker: Some(_) } => "held",
                When::Blocked(_) => "blocked",
                When::Waiting(_) => "waiting",
                When::Failed(_) => "error",
            };
            let due = forecast(row, now);
            json!({
                "state": state,
                "due": due.map(|due| DateTime::<Local>::from(due).to_rfc3339()),
                "eligible_at": row.eligible_at.map(|time| DateTime::<Local>::from(time).to_rfc3339()),
                "size": row.size,
                "category": row.what.category().name(),
                "kind": row.what.label(),
                "branch": row.branch,
                "path": relative(&row.path, home),
                "reason": row_reason(row, home),
                "saves": row.plan,
            })
        })
        .collect();
    Value::Array(rows)
}

pub(super) fn print_rows(rows: &[&Row], home: &Path, now: SystemTime, confirming: bool) {
    let branches: Vec<String> = rows
        .iter()
        .map(|row| row.branch.clone().unwrap_or_else(|| "-".into()))
        .collect();
    let width = branches
        .iter()
        .map(|branch| branch.chars().count())
        .max()
        .unwrap_or(0)
        .max("BRANCH".len());
    println!(
        "{:<16} {:<16} {:>7}  {:<18} {:<width$}  PATH (from ~)",
        "GOES", "ELIGIBLE (LOCAL)", "SIZE", "KIND", "BRANCH"
    );
    for (row, branch) in rows.iter().zip(&branches) {
        let size = row.size.map_or("-".into(), human_size);
        let eligible = row.eligible_at.map_or("-".into(), |time| {
            DateTime::<Local>::from(time)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        });
        let goes = if confirming {
            "if confirmed".into()
        } else {
            when_label(row, now)
        };
        println!(
            "{goes:<16} {eligible:<16} {size:>7}  {:<18} {branch:<width$}  {}",
            row.what.label(),
            relative(&row.path, home)
        );
        let prefix = match &row.when {
            When::Later { .. } => "then needs attention: ",
            When::Blocked(_) => "needs attention: ",
            _ => "",
        };
        if let Some(reason) = row_reason(row, home) {
            println!("{:<39}↳ {prefix}{reason}", "");
        } else if let Some(plan) = &row.plan {
            println!("{:<39}↳ {plan}", "");
        }
    }
}

/// Order: due now, then by due time, then needing attention, then waiting.
pub(super) fn sorted(rows: &[Row]) -> Vec<&Row> {
    let mut rows: Vec<_> = rows.iter().collect();
    rows.sort_by_key(|row| {
        let rank = match row.when {
            When::Now => 0,
            When::Later { .. } => 1,
            When::Blocked(_) => 2,
            When::Waiting(_) => 3,
            When::Failed(_) => 4,
        };
        (rank, row.eligible_at, row.path.clone())
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    pub(super) fn estimates_round_to_the_hourly_run() {
        let hour = UNIX_EPOCH + Duration::from_secs(10 * 3_600);
        assert_eq!(next_run(hour - Duration::from_nanos(1)), hour);
        assert_eq!(unix(next_run(hour)), 11 * 3_600);
        assert_eq!(unix(next_run(hour + Duration::from_nanos(1))), 11 * 3_600);
        assert_eq!(human_span(Duration::from_secs(26 * 3_600)), "1d 2h");
        assert_eq!(human_span(Duration::from_secs(90 * 60)), "1h 30m");
        assert_eq!(human_size(1_536), "1.5K");
    }
}
