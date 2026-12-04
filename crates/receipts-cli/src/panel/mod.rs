//! Read-only project presentation from an admitted controller's public facts.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fmt::{self, Write},
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use receipts_host_integration::private_fs::{HostDirectory, lock};
use serde::{Deserialize, Serialize};

const DOCUMENT: &str = "agents.html";
const LOCK: &str = ".agents.lock";
const MAX_BYTES: usize = 4 * 1024 * 1024;
const HISTORY_MS: u64 = 86_400_000;
const HISTORY_ROWS: usize = 32;
const ACTIVITY_LIMIT: usize = 32;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const HEADER: &str = "<!doctype html>\n<!-- receipts-panel-v1 ";
const END: &str = "</html>\n";

/// A controller-approved public identifier, never a prompt, path or credential.
/// The grammar also excludes markup, bidi and control characters.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct PublicId(String);

impl PublicId {
    pub fn new(value: &str) -> Result<Self, PanelError> {
        if value.is_empty()
            || value.len() > 128
            || !value.as_bytes()[0].is_ascii_alphanumeric()
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        {
            return Err(PanelError::InvalidPublicId);
        }
        Ok(Self(value.to_owned()))
    }
}

impl TryFrom<String> for PublicId {
    type Error = PanelError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptKey {
    pub project: PublicId,
    pub goal: PublicId,
    pub graph: PublicId,
    pub task: PublicId,
    pub attempt: PublicId,
    pub workspace: PublicId,
    pub role_binding: PublicId,
    pub handle_generation: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedRuntime {
    pub provider: PublicId,
    pub model: Option<PublicId>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessResult {
    Succeeded,
    Failed,
    Cancelled,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Lifecycle {
    Queued,
    Running,
    Finishing,
    Finished { at_ms: u64, result: ProcessResult },
}

impl Lifecycle {
    fn rank(self) -> u8 {
        match self {
            Self::Queued => 0,
            Self::Running => 1,
            Self::Finishing => 2,
            Self::Finished { .. } => 3,
        }
    }

    fn ended(self) -> Option<u64> {
        match self {
            Self::Finished { at_ms, .. } => Some(at_ms),
            _ => None,
        }
    }

    fn display(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Queued => ("waiting", "Queued", "Pending"),
            Self::Running => ("running", "Running", "Pending"),
            Self::Finishing => ("running", "Finishing", "Pending"),
            Self::Finished { result, .. } => match result {
                ProcessResult::Succeeded => ("success", "Finished", "Succeeded"),
                ProcessResult::Failed => ("failure", "Finished", "Failed"),
                ProcessResult::Cancelled => ("waiting", "Finished", "Cancelled"),
                ProcessResult::Unknown => ("waiting", "Finished", "Unknown"),
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Acceptance {
    Pending,
    Accepted,
    Rejected,
    Unknown,
}

impl Acceptance {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Accepted => "Accepted",
            Self::Rejected => "Rejected",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActivityKind {
    Started,
    Progress,
    ToolStarted,
    ToolCompleted,
    ToolFailed,
    Verification,
    EvidenceUnavailable,
}

impl ActivityKind {
    fn label(self) -> &'static str {
        match self {
            Self::Started => "Attempt started",
            Self::Progress => "Progress observed",
            Self::ToolStarted => "Tool started",
            Self::ToolCompleted => "Tool completed",
            Self::ToolFailed => "Tool failed",
            Self::Verification => "Verification observed",
            Self::EvidenceUnavailable => "Activity evidence unavailable",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Activity {
    pub sequence: u64,
    pub kind: ActivityKind,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptRow {
    pub key: AttemptKey,
    pub revision: u64,
    /// A locally allocated display ordinal, never a native session identifier.
    pub session_alias: Option<u64>,
    pub observed: Option<ObservedRuntime>,
    pub lifecycle: Lifecycle,
    pub acceptance: Acceptance,
    pub activity: Vec<Activity>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub generation: u64,
    pub revision: u64,
    pub observed_at_ms: u64,
    pub rows: Vec<AttemptRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelError {
    InvalidPublicId,
    ForeignProject,
    UnboundAttempt,
    DuplicateAttempt,
    InvalidSnapshot,
    StaleGeneration,
    StaleRevision,
    DuplicateRevision,
    LateActivity,
    DuplicateActivity,
    ContradictoryAttempt,
    OutputTooLarge,
    UnsafeStorage,
    InvalidDocument,
    StorageUnavailable,
}

impl fmt::Display for PanelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "agent panel: {self:?}")
    }
}

impl std::error::Error for PanelError {}

/// Publisher for one admitted project. The caller supplies an existing private
/// directory reserved for the panel, outside worktrees and other stores.
pub struct Panel {
    directory: HostDirectory,
    project: PublicId,
}

impl Panel {
    pub fn open(path: &Path, project: PublicId) -> Result<Self, PanelError> {
        let panel = Self {
            directory: HostDirectory::open(path).map_err(|_| PanelError::UnsafeStorage)?,
            project,
        };
        panel.verify_directory()?;
        Ok(panel)
    }

    /// Publishes a full frame. The controller supplies the separately admitted
    /// attempt keys. Publication conveys no execution or acceptance authority.
    pub fn publish(
        &self,
        snapshot: &Snapshot,
        members: &[AttemptKey],
    ) -> Result<PathBuf, PanelError> {
        self.validate(snapshot, members)?;
        self.verify_directory()?;
        let lock_name = OsStr::new(LOCK);
        let guard = self
            .directory
            .open_file(lock_name, true, true)
            .map_err(|_| PanelError::UnsafeStorage)?;
        if guard
            .metadata()
            .map_err(|_| PanelError::UnsafeStorage)?
            .mode()
            & 0o7777
            != 0o600
        {
            return Err(PanelError::UnsafeStorage);
        }
        lock(&guard).map_err(|_| PanelError::StorageUnavailable)?;
        self.verify_directory()?;
        self.directory
            .verify_file(lock_name, &guard, true)
            .map_err(|_| PanelError::UnsafeStorage)?;

        let previous = self.read_previous()?;
        if let Some(previous) = &previous {
            self.check_previous(previous, snapshot, members)?;
        }
        let page = render(&self.project, snapshot, previous.as_ref())?;
        self.verify_directory()?;
        self.directory
            .replace(OsStr::new(DOCUMENT), page.as_bytes())
            .map_err(|_| PanelError::StorageUnavailable)?;
        Ok(self.directory.path().join(DOCUMENT))
    }

    fn verify_directory(&self) -> Result<(), PanelError> {
        let valid = || -> io::Result<bool> {
            self.directory.verify()?;
            let meta = fs::symlink_metadata(self.directory.path())?;
            Ok(meta.is_dir() && meta.mode() & 0o7777 == 0o700)
        };
        if matches!(valid(), Ok(true)) {
            Ok(())
        } else {
            Err(PanelError::UnsafeStorage)
        }
    }

    fn read_previous(&self) -> Result<Option<Previous>, PanelError> {
        let name = OsStr::new(DOCUMENT);
        let file = match self.directory.open_file(name, false, true) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(PanelError::UnsafeStorage),
        };
        let meta = file.metadata().map_err(|_| PanelError::UnsafeStorage)?;
        if meta.mode() & 0o7777 != 0o600 {
            return Err(PanelError::UnsafeStorage);
        }
        if meta.len() > MAX_BYTES as u64 {
            return Err(PanelError::InvalidDocument);
        }
        let mut bytes = String::new();
        (&file)
            .take(MAX_BYTES as u64 + 1)
            .read_to_string(&mut bytes)
            .map_err(|_| PanelError::InvalidDocument)?;
        self.directory
            .verify_file(name, &file, true)
            .map_err(|_| PanelError::UnsafeStorage)?;
        if bytes.len() > MAX_BYTES || !bytes.ends_with(END) {
            return Err(PanelError::InvalidDocument);
        }
        let header = bytes
            .strip_prefix(HEADER)
            .and_then(|body| body.lines().next())
            .and_then(|line| line.strip_suffix(" -->"))
            .ok_or(PanelError::InvalidDocument)?;
        serde_json::from_str(header)
            .map(Some)
            .map_err(|_| PanelError::InvalidDocument)
    }

    fn validate(&self, snapshot: &Snapshot, members: &[AttemptKey]) -> Result<(), PanelError> {
        if snapshot.generation == 0
            || snapshot.revision == 0
            || !(1..=MAX_SAFE_INTEGER).contains(&snapshot.observed_at_ms)
        {
            return Err(PanelError::InvalidSnapshot);
        }
        if snapshot.rows.len().max(members.len()) > MAX_BYTES / 128 {
            return Err(PanelError::OutputTooLarge);
        }

        let mut admitted = BTreeMap::new();
        for member in members {
            if member.project != self.project {
                return Err(PanelError::ForeignProject);
            }
            if member.handle_generation == 0 {
                return Err(PanelError::InvalidSnapshot);
            }
            if admitted.insert(&member.attempt, member).is_some() {
                return Err(PanelError::DuplicateAttempt);
            }
        }
        let mut attempts = BTreeSet::new();
        let mut sessions = BTreeSet::new();
        for row in &snapshot.rows {
            if row.key.project != self.project {
                return Err(PanelError::ForeignProject);
            }
            if admitted.get(&row.key.attempt) != Some(&&row.key) {
                return Err(PanelError::UnboundAttempt);
            }
            if !attempts.insert(&row.key.attempt) {
                return Err(PanelError::DuplicateAttempt);
            }
            if row.key.handle_generation == 0
                || row.revision == 0
                || row.session_alias == Some(0)
                || row.activity.len() > ACTIVITY_LIMIT
                || row
                    .lifecycle
                    .ended()
                    .is_some_and(|at| at == 0 || at > snapshot.observed_at_ms)
            {
                return Err(PanelError::InvalidSnapshot);
            }
            if let Some(alias) = row.session_alias
                && !sessions.insert(alias)
            {
                return Err(PanelError::ContradictoryAttempt);
            }
            let mut last = 0;
            for activity in &row.activity {
                if activity.sequence == 0 {
                    return Err(PanelError::InvalidSnapshot);
                }
                if activity.sequence == last {
                    return Err(PanelError::DuplicateActivity);
                }
                if activity.sequence < last {
                    return Err(PanelError::LateActivity);
                }
                last = activity.sequence;
            }
        }
        Ok(())
    }

    fn check_previous(
        &self,
        previous: &Previous,
        snapshot: &Snapshot,
        members: &[AttemptKey],
    ) -> Result<(), PanelError> {
        use PanelError::*;
        if previous.project != self.project {
            return Err(ForeignProject);
        }
        let old = &previous.snapshot;
        if snapshot.generation < old.generation {
            return Err(StaleGeneration);
        }
        let same_generation = snapshot.generation == old.generation;
        if snapshot.observed_at_ms < old.observed_at_ms
            || (same_generation && snapshot.revision < old.revision)
        {
            return Err(StaleRevision);
        }
        if same_generation && snapshot.revision == old.revision {
            return Err(DuplicateRevision);
        }

        let mut old_rows: BTreeMap<_, _> = old.rows.iter().map(|r| (&r.key.attempt, r)).collect();
        let mut old_sessions = BTreeMap::new();
        if same_generation {
            for row in &old.rows {
                if let Some(alias) = row.session_alias {
                    old_sessions.insert(alias, &row.key);
                }
            }
        }
        for row in &snapshot.rows {
            if let Some(alias) = row.session_alias
                && old_sessions.get(&alias).is_some_and(|key| *key != &row.key)
            {
                return Err(ContradictoryAttempt);
            }
            if let Some(before) = old_rows.remove(&row.key.attempt) {
                if row.key != before.key
                    || row.lifecycle.rank() < before.lifecycle.rank()
                    || (before.lifecycle.ended().is_some() && row.lifecycle != before.lifecycle)
                    || (matches!(
                        before.acceptance,
                        Acceptance::Accepted | Acceptance::Rejected
                    ) && row.acceptance != before.acceptance)
                {
                    return Err(ContradictoryAttempt);
                }
                if same_generation {
                    if row.revision < before.revision {
                        return Err(StaleRevision);
                    }
                    if (row.revision == before.revision && row != before)
                        || (before.session_alias.is_some()
                            && row.session_alias != before.session_alias)
                    {
                        return Err(ContradictoryAttempt);
                    }
                    check_activity(&before.activity, &row.activity)?;
                }
            }
        }
        if members.iter().any(|key| {
            old_rows
                .get(&key.attempt)
                .is_some_and(|row| row.key == *key && row.lifecycle.ended().is_none())
        }) {
            return Err(InvalidSnapshot);
        }
        Ok(())
    }
}

fn check_activity(before: &[Activity], after: &[Activity]) -> Result<(), PanelError> {
    if after.last().map(|a| a.sequence) < before.last().map(|a| a.sequence) {
        return Err(PanelError::LateActivity);
    }
    for entry in after {
        if before
            .first()
            .is_some_and(|first| entry.sequence < first.sequence)
        {
            return Err(PanelError::LateActivity);
        }
        match before.binary_search_by_key(&entry.sequence, |a| a.sequence) {
            Ok(index) if before[index] != *entry => return Err(PanelError::ContradictoryAttempt),
            Err(index) if index < before.len() => return Err(PanelError::LateActivity),
            _ => {}
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Previous {
    project: PublicId,
    history_gap: bool,
    snapshot: Snapshot,
}

fn render(
    project: &PublicId,
    snapshot: &Snapshot,
    previous: Option<&Previous>,
) -> Result<String, PanelError> {
    let (active, mut finished): (Vec<_>, Vec<_>) = snapshot
        .rows
        .iter()
        .partition(|r| r.lifecycle.ended().is_none());
    let supplied_finished = finished.len();
    finished.retain(|r| snapshot.observed_at_ms - r.lifecycle.ended().unwrap() < HISTORY_MS);
    finished.sort_by_key(|r| (std::cmp::Reverse(r.lifecycle.ended()), &r.key.attempt));
    finished.truncate(HISTORY_ROWS);

    let history_gap = previous.is_some_and(|p| {
        p.history_gap
            || p.snapshot.generation != snapshot.generation
            || p.snapshot.revision.saturating_add(1) < snapshot.revision
    });

    let mut cards = String::new();
    for row in active.iter().chain(&finished) {
        render_row(&mut cards, row);
        if cards.len() > MAX_BYTES {
            return Err(PanelError::OutputTooLarge);
        }
    }
    if cards.is_empty() {
        cards.push_str("<p class=\"empty\">No agent attempts in this snapshot.</p>");
    }

    // Persist only the visible, allowlisted frame. PublicId cannot close an HTML comment.
    let marker = serde_json::json!({
        "project": project,
        "history_gap": history_gap,
        "snapshot": {
            "generation": snapshot.generation,
            "revision": snapshot.revision,
            "observed_at_ms": snapshot.observed_at_ms,
            "rows": active.iter().chain(&finished).collect::<Vec<_>>(),
        },
    })
    .to_string();

    let mut page = format!("{HEADER}{marker} -->\n");
    // One pass over the fixed template. Inserted text never becomes a placeholder.
    let mut parts = include_str!("panel.html").split("%%");
    page.push_str(parts.next().unwrap());
    while let Some(key) = parts.next() {
        match key {
            "project" => escape(&mut page, &project.0),
            "time" => write!(page, "{}", snapshot.observed_at_ms).unwrap(),
            "active" => write!(page, "{}", active.len()).unwrap(),
            "generation" => write!(page, "{}", snapshot.generation).unwrap(),
            "revision" => write!(page, "{}", snapshot.revision).unwrap(),
            "notices" => {
                if history_gap {
                    page.push_str("<p>Some earlier activity may be missing.</p>");
                }
                if supplied_finished > finished.len() {
                    page.push_str("<p>Older finished attempts were omitted.</p>");
                }
            }
            "rows" => page.push_str(&cards),
            _ => unreachable!("unknown panel template field"),
        }
        page.push_str(parts.next().unwrap());
    }
    if page.len() > MAX_BYTES {
        return Err(PanelError::OutputTooLarge);
    }
    Ok(page)
}

fn render_row(out: &mut String, row: &AttemptRow) {
    let (tone, phase, result) = row.lifecycle.display();
    write!(out, "<article class=\"agent\" data-phase=\"{phase}\"").unwrap();
    if let Some(at) = row.lifecycle.ended() {
        write!(out, " data-ended=\"{at}\"").unwrap();
    }
    out.push_str("><header class=\"row-head\"><h2>");
    escape(out, &row.key.task.0);
    write!(
        out,
        "</h2><span class=\"state {tone}\">{phase}</span></header><dl>"
    )
    .unwrap();
    field(out, "Attempt", &row.key.attempt.0);
    field(out, "Workspace", &row.key.workspace.0);
    field(out, "Goal", &row.key.goal.0);
    field(out, "Graph", &row.key.graph.0);
    field(out, "Role binding", &row.key.role_binding.0);
    field(
        out,
        "Handle generation",
        &row.key.handle_generation.to_string(),
    );
    match row.session_alias {
        Some(alias) => field(out, "Session", &format!("Session {alias}")),
        None => field(out, "Session", "Unknown"),
    }
    let observed = row.observed.as_ref();
    field(
        out,
        "Provider",
        observed.map_or("Unknown", |o| &o.provider.0),
    );
    field(
        out,
        "Model",
        observed
            .and_then(|o| o.model.as_ref())
            .map_or("Unknown", |m| &m.0),
    );
    field(out, "Process result", result);
    field(out, "Acceptance", row.acceptance.label());
    out.push_str("</dl><details><summary>Activity");
    if let Some(last) = row.activity.last() {
        write!(out, " · {}", last.kind.label()).unwrap();
    }
    out.push_str("</summary>");
    if row.activity.is_empty() {
        out.push_str("<p>No activity observed.</p>");
    } else {
        let contiguous = row
            .activity
            .windows(2)
            .all(|pair| pair[0].sequence + 1 == pair[1].sequence);
        if row.activity[0].sequence != 1 || !contiguous {
            out.push_str("<p>Activity history is incomplete.</p>");
        }
        out.push_str("<ol>");
        for entry in row.activity.iter().rev() {
            write!(
                out,
                "<li value=\"{}\">{}</li>",
                entry.sequence,
                entry.kind.label()
            )
            .unwrap();
        }
        out.push_str("</ol>");
    }
    out.push_str("</details></article>");
}

fn field(out: &mut String, label: &str, value: &str) {
    write!(out, "<div><dt>{label}</dt><dd>").unwrap();
    escape(out, value);
    out.push_str("</dd></div>");
}

fn escape(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            ch if ch.is_control()
                || matches!(
                    ch,
                    '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                ) =>
            {
                write!(out, "\\u{{{:x}}}", u32::from(ch)).unwrap()
            }
            ch => out.push(ch),
        }
    }
}
