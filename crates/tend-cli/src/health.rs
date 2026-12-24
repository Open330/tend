//! `tend health` — recent collaboration IPC traffic against the period just
//! before it, from the daemon's audit ledger. Read-only: it opens the live
//! ledger and its one rotated generation and never contacts the daemon.
//!
//! Only counts leave this module. Rows are decoded into [`Row`], which has no
//! field for an identity, target, path or error text. See `docs/HEALTH.md`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tend::collaboration_audit::{
    rotated_path, CollaborationAuditOperation, COLLABORATION_AUDIT_SCHEMA_VERSION,
};
use tend::{paths, Config};
use time::{Duration, OffsetDateTime, UtcOffset};

/// Longest window either option accepts.
const MAX_WINDOW: Duration = Duration::days(366);
/// A window with less retained time than this (or than itself, when shorter)
/// gets no hourly rate, and one under an hour is never judged.
const MIN_RATE_SPAN: Duration = Duration::HOUR;
/// Calls each side needs before a change is judged.
const MIN_CALLS: u64 = 100;
/// Failures the current window needs before its error share is judged high.
const MIN_FAILURES: u64 = 10;
/// Growth that counts as elevated.
const ELEVATED_RATIO: f64 = 2.0;
/// Absolute growth a share also needs, so 0.1% to 0.2% is not a signal.
const MIN_ERROR_SHARE_RISE: f64 = 0.01;
const MIN_QUEUE_SHARE_RISE: f64 = 0.2;

const CAVEATS: &[&str] = &[
    "Calls are daemon IPC operations in the audit ledger, not model calls or tokens.",
    "Hourly rates divide by retained hours. A stopped daemon or a failed append looks like silence.",
    "Successful console decision reads are held for up to 5 minutes, so the newest may not be written yet.",
    "A coalesced line counts wholly in the window of its last read; boundary calls may belong to the window before.",
    "Relay-declared reads are the caller's own unverified claim. Undeclared does not mean local.",
    "Conditional hits cover only reads with a recorded outcome; older coalesced lines do not have one.",
    "The overall conditional share mixes mailbox and queue reads. Judge polling by the queue share and its coverage.",
    "Unchanged is not free: the daemon still reads and compares the whole queue. At most the reply is smaller.",
];

#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Current window, ending now (units: m, h, d, w).
    #[arg(long, value_name = "DURATION", default_value = "24h", value_parser = parse_window)]
    since: Duration,
    /// Baseline window, ending where the current one starts.
    #[arg(long, value_name = "DURATION", default_value = "7d", value_parser = parse_window)]
    compare: Duration,
    /// Also show per-operation counts, ledger details and how to read them.
    #[arg(long)]
    explain: bool,
    /// Print the whole report as JSON (always includes the details).
    #[arg(long)]
    json: bool,
}

pub(crate) fn run(args: &Args, cfg: &Config) -> Result<()> {
    let report = build(
        ledger_path(cfg).as_deref(),
        cfg.collaboration.enabled,
        OffsetDateTime::now_utc(),
        args.since,
        args.compare,
        Limits::default(),
    );
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render(&report, args.explain));
    }
    Ok(())
}

/// The ledger tendd writes with this config.
fn ledger_path(cfg: &Config) -> Option<PathBuf> {
    cfg.collaboration
        .path
        .as_ref()
        .map(|mailbox| mailbox.with_file_name(paths::COLLABORATION_AUDIT_FILENAME))
        .or_else(paths::default_collaboration_audit_file)
}

fn parse_window(raw: &str) -> Result<Duration, String> {
    let invalid = || "use a positive whole number and a unit: 30m, 24h, 7d, 2w".to_owned();
    let raw = raw.trim();
    let (at, unit) = raw.char_indices().last().ok_or_else(invalid)?;
    let seconds: i64 = match unit {
        'm' => 60,
        'h' => 3_600,
        'd' => 86_400,
        'w' => 604_800,
        _ => return Err(invalid()),
    };
    let amount: u32 = raw[..at].parse().map_err(|_| invalid())?;
    let window = Duration::seconds(i64::from(amount) * seconds);
    if window.is_zero() {
        return Err(invalid());
    }
    if window > MAX_WINDOW {
        return Err(format!("at most {} days", MAX_WINDOW.whole_days()));
    }
    Ok(window)
}

// ---- Reading the ledger -------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Limits {
    /// Newest bytes read from one generation.
    file_bytes: u64,
    /// A longer line is skipped and counted, never held in memory.
    line_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            file_bytes: 64 * 1024 * 1024,
            line_bytes: 1024 * 1024,
        }
    }
}

/// The only ledger fields this command decodes. `conditional_samples` and
/// `conditional_hits` are optional on a coalesced line: how many of its reads
/// recorded a conditional outcome, and how many of those were unchanged.
#[derive(Debug, Deserialize)]
struct Row {
    #[serde(default)]
    v: u32,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    operation: String,
    #[serde(default)]
    decision_relay: bool,
    #[serde(default)]
    conditional_unchanged: Option<bool>,
    #[serde(default)]
    conditional_samples: Option<u64>,
    #[serde(default)]
    conditional_hits: Option<u64>,
    #[serde(default)]
    coalesced_reads: Option<u64>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    first_at: Option<OffsetDateTime>,
    ok: bool,
}

impl Row {
    /// Whether the coalescing fields can be true. The daemon merges only
    /// successful reads, so a line claiming otherwise is damaged, and its
    /// multiplier must not reach the counts.
    fn consistent(&self) -> bool {
        self.first_at.is_none_or(|first| first <= self.at)
            && self
                .coalesced_reads
                .is_none_or(|reads| reads == 1 || (reads > 1 && self.ok))
    }

    /// The conditional outcomes this line recorded for its `calls`.
    fn conditional(&self, calls: u64) -> Conditional {
        let mut outcome = Conditional::default();
        match (self.conditional_samples, self.conditional_hits) {
            // A failed read has no conditional outcome, whatever it claims.
            _ if !self.ok => {}
            (Some(samples), Some(hits)) if hits <= samples && samples <= calls => {
                outcome.samples = samples;
                outcome.hits = hits;
            }
            // Without usable counters a coalesced line's flag describes only
            // its last read, so it says nothing about the others.
            _ if calls > 1 => outcome.unknown_calls = calls,
            _ => {
                if let Some(unchanged) = self.conditional_unchanged {
                    outcome.samples = 1;
                    outcome.hits = u64::from(unchanged);
                }
            }
        }
        outcome
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum FileState {
    Read,
    /// Only the newest [`Limits::file_bytes`] were read.
    ReadTail,
    Missing,
    /// Not read because the newer generation was already cut to its tail.
    NotRead,
    Unreadable,
}

#[derive(Debug, Serialize)]
struct Ledger {
    /// Whether this config has the daemon record collaboration calls at all.
    recording: bool,
    current_file: FileState,
    previous_file: FileState,
    /// The ledger kept rotating while it was opened; records may be missing.
    rotated_while_opening: bool,
    lines: u64,
    malformed_lines: u64,
    oversized_lines: u64,
    unsupported_version_lines: u64,
    /// Unfinished last line of a file, normal while the daemon is writing.
    incomplete_last_lines: u64,
    records_after_report_time: u64,
    #[serde(with = "time::serde::rfc3339::option")]
    first_record_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    last_record_at: Option<OffsetDateTime>,
}

impl Ledger {
    fn skipped_lines(&self) -> u64 {
        self.malformed_lines + self.oversized_lines + self.unsupported_version_lines
    }

    fn unreadable(&self) -> bool {
        self.rotated_while_opening
            || [self.current_file, self.previous_file].contains(&FileState::Unreadable)
    }
}

#[derive(Debug, Default, Serialize)]
struct OperationCounts {
    calls: u64,
    failed: u64,
}

#[derive(Debug, Default, Clone, Copy, Serialize)]
struct Conditional {
    samples: u64,
    hits: u64,
    /// Calls on coalesced lines whose conditional outcomes were not recorded.
    unknown_calls: u64,
}

impl Conditional {
    fn add(&mut self, other: Self) {
        add(&mut self.samples, other.samples);
        add(&mut self.hits, other.hits);
        add(&mut self.unknown_calls, other.unknown_calls);
    }
}

/// `decision_queue` reads alone. Every call is exactly one of `failed`,
/// `conditional.samples`, `conditional.unknown_calls` or `no_outcome_calls`.
#[derive(Debug, Default, Serialize)]
struct QueueReads {
    calls: u64,
    failed: u64,
    conditional: Conditional,
    /// Successful reads known to have recorded no outcome, such as plain ones.
    no_outcome_calls: u64,
}

impl QueueReads {
    fn add(&mut self, calls: u64, ok: bool, outcome: Conditional) {
        add(&mut self.calls, calls);
        if ok {
            self.conditional.add(outcome);
            add(
                &mut self.no_outcome_calls,
                calls - outcome.samples - outcome.unknown_calls,
            );
        } else {
            add(&mut self.failed, calls);
        }
    }

    /// Reads that could have an outcome: the denominator of its coverage.
    fn succeeded(&self) -> u64 {
        self.calls - self.failed
    }
}

/// Logical calls: a coalesced line counts as every read it stands for.
#[derive(Debug, Default, Serialize)]
struct Counts {
    calls: u64,
    failed: u64,
    queue_reads: u64,
    relay_declared: u64,
    coalesced_lines: u64,
    /// Calls on coalesced lines that began before this window.
    boundary_calls: u64,
    /// Every operation together: mailbox reads record outcomes too.
    conditional: Conditional,
    queue: QueueReads,
    /// The part of `queue` whose caller declared itself a relay.
    queue_relay_declared: QueueReads,
    by_operation: BTreeMap<String, OperationCounts>,
}

impl Counts {
    fn add(&mut self, row: Row, window_start: OffsetDateTime) {
        let calls = row.coalesced_reads.unwrap_or(1);
        let outcome = row.conditional(calls);
        // Print only names this build knows; the ledger is still just a file.
        let known = serde_json::from_value::<CollaborationAuditOperation>(
            serde_json::Value::String(row.operation.clone()),
        )
        .is_ok();
        let operation = if known {
            row.operation
        } else {
            "other".to_owned()
        };

        add(&mut self.calls, calls);
        self.conditional.add(outcome);
        if operation == "decision_queue" {
            add(&mut self.queue_reads, calls);
            self.queue.add(calls, row.ok, outcome);
            if row.decision_relay {
                self.queue_relay_declared.add(calls, row.ok, outcome);
            }
        }
        if row.decision_relay {
            add(&mut self.relay_declared, calls);
        }
        let entry = self.by_operation.entry(operation).or_default();
        add(&mut entry.calls, calls);
        if !row.ok {
            add(&mut entry.failed, calls);
            add(&mut self.failed, calls);
        }
        if calls > 1 {
            self.coalesced_lines += 1;
            if row.first_at.is_some_and(|first| first < window_start) {
                add(&mut self.boundary_calls, calls);
            }
        }
    }
}

fn add(total: &mut u64, value: u64) {
    *total = total.saturating_add(value);
}

struct Scan {
    now: OffsetDateTime,
    current_start: OffsetDateTime,
    baseline_start: OffsetDateTime,
    ledger: Ledger,
    current: Counts,
    baseline: Counts,
}

impl Scan {
    fn line(&mut self, line: &[u8], ended: bool) {
        if line.trim_ascii().is_empty() {
            return;
        }
        self.ledger.lines += 1;
        let Ok(row) = serde_json::from_slice::<Row>(line) else {
            if ended {
                self.ledger.malformed_lines += 1;
            } else {
                self.ledger.incomplete_last_lines += 1;
            }
            return;
        };
        if row.v != COLLABORATION_AUDIT_SCHEMA_VERSION {
            self.ledger.unsupported_version_lines += 1;
            return;
        }
        if !row.consistent() {
            self.ledger.malformed_lines += 1;
            return;
        }
        let at = row.at.to_offset(UtcOffset::UTC);
        if at > self.now {
            self.ledger.records_after_report_time += 1;
            return;
        }
        let first = &mut self.ledger.first_record_at;
        *first = Some(first.map_or(at, |first| first.min(at)));
        self.ledger.last_record_at = self.ledger.last_record_at.max(Some(at));
        if at >= self.current_start {
            self.current.add(row, self.current_start);
        } else if at >= self.baseline_start {
            self.baseline.add(row, self.baseline_start);
        }
    }

    /// Streams one generation; true when only its tail was read.
    fn file(&mut self, mut file: File, limits: Limits) -> io::Result<bool> {
        // The length is fixed here, so a ledger being appended to still ends.
        let len = file.metadata()?.len();
        let tail = len > limits.file_bytes;
        if tail {
            file.seek(SeekFrom::Start(len - limits.file_bytes))?;
        }
        let mut reader = BufReader::new(file.take(limits.file_bytes.min(len)));
        if tail {
            reader.skip_until(b'\n')?;
        }
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader
                .by_ref()
                .take(limits.line_bytes + 1)
                .read_until(b'\n', &mut line)?;
            if read == 0 {
                return Ok(tail);
            }
            let ended = line.last() == Some(&b'\n');
            if !ended && line.len() as u64 > limits.line_bytes {
                self.ledger.lines += 1;
                self.ledger.oversized_lines += 1;
                reader.skip_until(b'\n')?;
                continue;
            }
            self.line(&line, ended);
        }
    }

    fn read(&mut self, path: &Path, limits: Limits) {
        let (current, previous, settled) = open_generations(path);
        self.ledger.rotated_while_opening = !settled;
        self.ledger.current_file = self.generation(current, limits);
        // Reading older records below a cut would hide the hole between them.
        self.ledger.previous_file = if self.ledger.current_file == FileState::ReadTail {
            FileState::NotRead
        } else {
            self.generation(previous, limits)
        };
    }

    fn generation(&mut self, opened: io::Result<Option<File>>, limits: Limits) -> FileState {
        match opened {
            Ok(None) => FileState::Missing,
            Ok(Some(file)) => match self.file(file, limits) {
                Ok(false) => FileState::Read,
                Ok(true) => FileState::ReadTail,
                Err(_) => FileState::Unreadable,
            },
            Err(_) => FileState::Unreadable,
        }
    }
}

type Opened = io::Result<Option<File>>;

/// Opens both generations as one consistent pair. Only a rotation changes the
/// previous file, so an unchanged one means none happened in between, which
/// would otherwise drop a whole generation or count it twice.
fn open_generations(path: &Path) -> (Opened, Opened, bool) {
    let previous_path = rotated_path(path);
    let stamp = || {
        std::fs::metadata(&previous_path)
            .ok()
            .map(|meta| (meta.len(), meta.modified().ok()))
    };
    let mut attempts = 0;
    loop {
        let before = stamp();
        let previous = open(&previous_path);
        let current = open(path);
        let settled = stamp() == before;
        attempts += 1;
        if settled || attempts == 3 {
            return (current, previous, settled);
        }
    }
}

fn open(path: &Path) -> Opened {
    let opened = std::fs::metadata(path).and_then(|meta| {
        if meta.is_file() {
            File::open(path)
        } else {
            // Opening a FIFO would block.
            Err(io::ErrorKind::InvalidInput.into())
        }
    });
    match opened {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// ---- The report -----------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Coverage {
    /// Retained records reach back past the window's start and none were
    /// skipped. Not proof that the daemon ran throughout.
    Spanned,
    Partial,
    Missing,
}

#[derive(Debug, Serialize)]
struct Window {
    #[serde(with = "time::serde::rfc3339")]
    start: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    end: OffsetDateTime,
    hours: f64,
    /// Hours from the oldest retained record (or `start`) to `end`.
    retained_hours: f64,
    coverage: Coverage,
    /// Absent when nothing is retained: unknown, not zero.
    counts: Option<Counts>,
    calls_per_hour: Option<f64>,
    non_queue_calls_per_hour: Option<f64>,
    failed_per_hour: Option<f64>,
    queue_reads_per_hour: Option<f64>,
    relay_declared_per_hour: Option<f64>,
    error_share: Option<f64>,
    queue_share: Option<f64>,
    /// Every operation together; see `queue_unchanged_share` for the queue.
    conditional_hit_share: Option<f64>,
    /// Unchanged / known outcomes, `decision_queue` reads only.
    queue_unchanged_share: Option<f64>,
    /// Known outcomes / successful `decision_queue` reads.
    queue_outcome_coverage: Option<f64>,
    queue_relay_declared_unchanged_share: Option<f64>,
    queue_relay_declared_outcome_coverage: Option<f64>,
}

impl Window {
    fn new(start: OffsetDateTime, end: OffsetDateTime, ledger: &Ledger, counts: Counts) -> Self {
        let length = end - start;
        let retained = ledger
            .first_record_at
            .map_or(Duration::ZERO, |first| end - first.max(start))
            .max(Duration::ZERO);
        let coverage = if retained.is_zero() {
            Coverage::Missing
        } else if retained < length || ledger.unreadable() || ledger.skipped_lines() > 0 {
            Coverage::Partial
        } else {
            Coverage::Spanned
        };
        let retained_hours = hours(retained);
        let counts = (coverage != Coverage::Missing).then_some(counts);
        let per_hour = |value: fn(&Counts) -> u64| {
            counts
                .as_ref()
                .filter(|_| retained >= length.min(MIN_RATE_SPAN))
                .map(|counts| float(value(counts)) / retained_hours)
        };
        let share_of = |part: fn(&Counts) -> u64, whole: fn(&Counts) -> u64| {
            counts
                .as_ref()
                .and_then(|counts| share(part(counts), whole(counts)))
        };
        Self {
            start,
            end,
            hours: hours(length),
            retained_hours,
            coverage,
            calls_per_hour: per_hour(|c| c.calls),
            non_queue_calls_per_hour: per_hour(|c| c.calls - c.queue_reads),
            failed_per_hour: per_hour(|c| c.failed),
            queue_reads_per_hour: per_hour(|c| c.queue_reads),
            relay_declared_per_hour: per_hour(|c| c.relay_declared),
            error_share: share_of(|c| c.failed, |c| c.calls),
            queue_share: share_of(|c| c.queue_reads, |c| c.calls),
            conditional_hit_share: share_of(|c| c.conditional.hits, |c| c.conditional.samples),
            queue_unchanged_share: share_of(
                |c| c.queue.conditional.hits,
                |c| c.queue.conditional.samples,
            ),
            queue_outcome_coverage: share_of(
                |c| c.queue.conditional.samples,
                |c| c.queue.succeeded(),
            ),
            queue_relay_declared_unchanged_share: share_of(
                |c| c.queue_relay_declared.conditional.hits,
                |c| c.queue_relay_declared.conditional.samples,
            ),
            queue_relay_declared_outcome_coverage: share_of(
                |c| c.queue_relay_declared.conditional.samples,
                |c| c.queue_relay_declared.succeeded(),
            ),
            counts,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Elevated,
    NotElevated,
    /// Not enough evidence either way.
    Insufficient,
}

#[derive(Debug, Serialize)]
struct Comparison {
    metric: &'static str,
    verdict: Verdict,
    current: Option<f64>,
    baseline: Option<f64>,
    /// Absent when the baseline is zero or unknown.
    ratio: Option<f64>,
    /// Why the verdict is `insufficient`.
    reason: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct Report {
    schema: u32,
    #[serde(with = "time::serde::rfc3339")]
    generated_at: OffsetDateTime,
    ledger: Ledger,
    current: Window,
    baseline: Window,
    comparisons: Vec<Comparison>,
    caveats: &'static [&'static str],
}

fn build(
    path: Option<&Path>,
    recording: bool,
    now: OffsetDateTime,
    since: Duration,
    compare_with: Duration,
    limits: Limits,
) -> Report {
    let current_start = now - since;
    let baseline_start = current_start - compare_with;
    let mut scan = Scan {
        now,
        current_start,
        baseline_start,
        ledger: Ledger {
            recording,
            current_file: FileState::Missing,
            previous_file: FileState::Missing,
            rotated_while_opening: false,
            lines: 0,
            malformed_lines: 0,
            oversized_lines: 0,
            unsupported_version_lines: 0,
            incomplete_last_lines: 0,
            records_after_report_time: 0,
            first_record_at: None,
            last_record_at: None,
        },
        current: Counts::default(),
        baseline: Counts::default(),
    };
    if let Some(path) = path {
        scan.read(path, limits);
    }
    let ledger = scan.ledger;
    let current = Window::new(current_start, now, &ledger, scan.current);
    let baseline = Window::new(baseline_start, current_start, &ledger, scan.baseline);
    let comparisons = compare(&ledger, &current, &baseline);
    Report {
        schema: 1,
        generated_at: now,
        ledger,
        current,
        baseline,
        comparisons,
        caveats: CAVEATS,
    }
}

/// Why nothing in these windows can be compared, if so.
fn incomparable(ledger: &Ledger, current: &Window, baseline: &Window) -> Option<&'static str> {
    if !ledger.recording {
        Some("collaboration is disabled in this config")
    } else if ledger.unreadable() {
        Some("part of the ledger could not be read")
    } else if ledger.skipped_lines().saturating_mul(100) > ledger.lines {
        Some("over 1% of ledger lines were skipped")
    } else if current.counts.is_none() || baseline.counts.is_none() {
        Some("a window has no retained records")
    } else if current.retained_hours < hours(MIN_RATE_SPAN) {
        Some("the current window has under 1 retained hour")
    } else if baseline.retained_hours < current.retained_hours {
        Some("the baseline retains less time than the current window")
    } else {
        None
    }
}

fn compare(ledger: &Ledger, current: &Window, baseline: &Window) -> Vec<Comparison> {
    let blocked = incomparable(ledger, current, baseline);
    let sparse = |count: fn(&Counts) -> u64, reason: &'static str| {
        let enough = |window: &Window| {
            window
                .counts
                .as_ref()
                .is_some_and(|counts| count(counts) >= MIN_CALLS)
        };
        blocked.or_else(|| (!(enough(current) && enough(baseline))).then_some(reason))
    };
    let failures = current.counts.as_ref().map_or(0, |counts| counts.failed);
    let sparse_queue = sparse(|c| c.queue_reads, "under 100 queue reads in a window");
    vec![
        // Queue polling has its own lines: counting it here would blame other
        // traffic for a chatty console, or a daemon that began recording it.
        judge(
            "non_queue_calls_per_hour",
            current.non_queue_calls_per_hour,
            baseline.non_queue_calls_per_hour,
            sparse(
                |c| c.calls - c.queue_reads,
                "under 100 non-queue calls in a window",
            ),
            grew(
                current.non_queue_calls_per_hour,
                baseline.non_queue_calls_per_hour,
                0.0,
            ),
        ),
        // A share also moves when the rest of the traffic does, so the
        // failures or reads themselves must have grown too.
        judge(
            "error_share",
            current.error_share,
            baseline.error_share,
            sparse(|c| c.calls, "under 100 calls in a window"),
            failures >= MIN_FAILURES
                && grew(
                    current.error_share,
                    baseline.error_share,
                    MIN_ERROR_SHARE_RISE,
                )
                && grew(current.failed_per_hour, baseline.failed_per_hour, 0.0),
        ),
        // Judged apart from the share, which cannot rise 20 points once
        // polling is already most of the traffic.
        judge(
            "queue_reads_per_hour",
            current.queue_reads_per_hour,
            baseline.queue_reads_per_hour,
            sparse_queue,
            grew(
                current.queue_reads_per_hour,
                baseline.queue_reads_per_hour,
                0.0,
            ),
        ),
        judge(
            "queue_share",
            current.queue_share,
            baseline.queue_share,
            sparse_queue,
            rose(
                current.queue_share,
                baseline.queue_share,
                MIN_QUEUE_SHARE_RISE,
            ) && grew(
                current.queue_reads_per_hour,
                baseline.queue_reads_per_hour,
                0.0,
            ),
        ),
    ]
}

fn judge(
    metric: &'static str,
    current: Option<f64>,
    baseline: Option<f64>,
    reason: Option<&'static str>,
    elevated: bool,
) -> Comparison {
    Comparison {
        metric,
        verdict: match (reason, elevated) {
            (Some(_), _) => Verdict::Insufficient,
            (None, true) => Verdict::Elevated,
            (None, false) => Verdict::NotElevated,
        },
        current,
        baseline,
        ratio: current
            .zip(baseline)
            .filter(|(_, baseline)| *baseline > 0.0)
            .map(|(current, baseline)| current / baseline),
        reason,
    }
}

fn rose(current: Option<f64>, baseline: Option<f64>, by: f64) -> bool {
    current
        .zip(baseline)
        .is_some_and(|(current, baseline)| current - baseline >= by)
}

fn grew(current: Option<f64>, baseline: Option<f64>, by: f64) -> bool {
    rose(current, baseline, by)
        && current
            .zip(baseline)
            .is_some_and(|(current, baseline)| current >= baseline * ELEVATED_RATIO)
}

#[allow(clippy::cast_precision_loss)] // display ratios; exact counts are kept beside them
fn float(value: u64) -> f64 {
    value as f64
}

fn share(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| float(part) / float(whole))
}

fn hours(duration: Duration) -> f64 {
    duration.as_seconds_f64() / 3_600.0
}

// ---- Text output ------------------------------------------------------------

fn utc(at: OffsetDateTime) -> String {
    let at = at.to_offset(UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute()
    )
}

fn number(value: Option<f64>) -> String {
    value.map_or_else(|| "unknown".into(), |value| format!("{value:.1}"))
}

fn percent(value: Option<f64>) -> String {
    value.map_or_else(
        || "unknown".into(),
        |value| format!("{:.1}%", value * 100.0),
    )
}

fn count(window: &Window, value: fn(&Counts) -> u64) -> String {
    window
        .counts
        .as_ref()
        .map_or_else(|| "unknown".into(), |counts| value(counts).to_string())
}

fn render(report: &Report, explain: bool) -> String {
    let (current, baseline) = (&report.current, &report.baseline);
    let mut out = String::from("Collaboration IPC health (UTC)\n");
    for (label, window) in [("Current", current), ("Baseline", baseline)] {
        let coverage = match window.coverage {
            Coverage::Spanned => "ledger spans it".to_owned(),
            Coverage::Partial => format!(
                "partial: {:.1} of {:.1} h retained",
                window.retained_hours, window.hours
            ),
            Coverage::Missing => "no retained records: unknown, not zero".to_owned(),
        };
        let _ = writeln!(
            out,
            "  {label:<9} {} to {}  {coverage}",
            utc(window.start),
            utc(window.end)
        );
    }
    render_gaps(&mut out, &report.ledger);

    let _ = writeln!(out, "\n  {:<24} {:>12} {:>12}", "", "current", "baseline");
    let mut row = |label: &str, value: &dyn Fn(&Window) -> String| {
        let _ = writeln!(
            out,
            "  {label:<24} {:>12} {:>12}",
            value(current),
            value(baseline)
        );
    };
    row("calls", &|w| count(w, |c| c.calls));
    row("calls/h", &|w| number(w.calls_per_hour));
    row("non-queue calls/h", &|w| number(w.non_queue_calls_per_hour));
    row("failed", &|w| count(w, |c| c.failed));
    row("failed/h", &|w| number(w.failed_per_hour));
    row("error share", &|w| percent(w.error_share));
    row("queue reads/h", &|w| number(w.queue_reads_per_hour));
    row("queue share", &|w| percent(w.queue_share));
    row("relay-declared reads", &|w| count(w, |c| c.relay_declared));
    row("conditional hits (all)", &|w| {
        percent(w.conditional_hit_share)
    });
    row("queue failed", &|w| count(w, |c| c.queue.failed));
    row("queue unchanged", &|w| percent(w.queue_unchanged_share));
    row("queue outcome coverage", &|w| {
        percent(w.queue_outcome_coverage)
    });
    row("queue unknown coalesced", &|w| {
        count(w, |c| c.queue.conditional.unknown_calls)
    });
    row("relay queue unchanged", &|w| {
        percent(w.queue_relay_declared_unchanged_share)
    });
    row("relay outcome coverage", &|w| {
        percent(w.queue_relay_declared_outcome_coverage)
    });

    out.push_str("\nCompared per retained hour:\n");
    for item in &report.comparisons {
        let (label, value): (_, fn(Option<f64>) -> String) = match item.metric {
            "error_share" => ("error share", percent),
            "queue_share" => ("queue share", percent),
            "queue_reads_per_hour" => ("queue reads/h", number),
            _ => ("non-queue calls/h", number),
        };
        let verdict = match item.verdict {
            Verdict::Elevated => format!(
                "ELEVATED, {} from {}",
                value(item.current),
                value(item.baseline)
            ),
            Verdict::NotElevated => "not elevated".to_owned(),
            Verdict::Insufficient => {
                format!("not judged: {}", item.reason.unwrap_or("too little data"))
            }
        };
        let _ = writeln!(out, "  {label:<24} {verdict}");
    }
    if explain {
        render_details(&mut out, report);
    } else {
        out.push_str(
            "\nCounts are IPC calls, not model usage. Unchanged queue reads are not free: the\n\
             daemon still reads the whole queue. `--explain` shows limits.\n",
        );
    }
    out
}

/// What could not be read. Never names a path.
fn render_gaps(out: &mut String, ledger: &Ledger) {
    if !ledger.recording {
        out.push_str("  Collaboration is disabled in this config: new calls are not recorded.\n");
    }
    for (label, state) in [
        ("current", ledger.current_file),
        ("previous", ledger.previous_file),
    ] {
        let problem = match state {
            FileState::Unreadable => "could not be read",
            FileState::ReadTail => "is too large: only its newest part was read",
            FileState::NotRead => "was not read: the newer file already hit the size limit",
            FileState::Missing if label == "current" => "is missing",
            FileState::Missing | FileState::Read => continue,
        };
        let _ = writeln!(out, "  The {label} ledger file {problem}.");
    }
    if ledger.rotated_while_opening {
        out.push_str("  The ledger kept rotating while it was opened; try again.\n");
    }
    if ledger.skipped_lines() > 0 {
        let _ = writeln!(
            out,
            "  Skipped {} of {} ledger lines ({} malformed, {} oversized, {} unsupported version).",
            ledger.skipped_lines(),
            ledger.lines,
            ledger.malformed_lines,
            ledger.oversized_lines,
            ledger.unsupported_version_lines
        );
    }
}

fn render_details(out: &mut String, report: &Report) {
    let ledger = &report.ledger;
    let at = |at: Option<OffsetDateTime>| at.map_or_else(|| "none".into(), utc);
    let _ = writeln!(
        out,
        "\nLedger: {} lines, records {} to {}; {} unfinished, {} newer than this report",
        ledger.lines,
        at(ledger.first_record_at),
        at(ledger.last_record_at),
        ledger.incomplete_last_lines,
        ledger.records_after_report_time
    );
    for (label, window) in [("Current", &report.current), ("Baseline", &report.baseline)] {
        let Some(counts) = &window.counts else {
            let _ = writeln!(out, "\n{label}: unknown");
            continue;
        };
        let _ = writeln!(
            out,
            "\n{label}: {} coalesced lines, {} boundary calls; all conditional {} hits / {} known, {} unknown",
            counts.coalesced_lines,
            counts.boundary_calls,
            counts.conditional.hits,
            counts.conditional.samples,
            counts.conditional.unknown_calls
        );
        for (label, reads) in [
            ("queue", &counts.queue),
            ("relay-declared queue", &counts.queue_relay_declared),
        ] {
            let _ = writeln!(
                out,
                "  {label}: {} reads, {} failed; {} unchanged / {} known, {} unknown coalesced, {} no outcome",
                reads.calls,
                reads.failed,
                reads.conditional.hits,
                reads.conditional.samples,
                reads.conditional.unknown_calls,
                reads.no_outcome_calls
            );
        }
        for (operation, entry) in &counts.by_operation {
            let _ = writeln!(
                out,
                "  {operation:<30} {:>10} calls {:>8} failed",
                entry.calls, entry.failed
            );
        }
    }
    let _ = writeln!(
        out,
        "\nElevated means at least {ELEVATED_RATIO}x the baseline, with at least {MIN_CALLS} calls on each side.\n\
         Error share also needs {MIN_FAILURES} failures and a 1 point rise; queue share is judged on a\n\
         20 point rise with {ELEVATED_RATIO}x the reads per hour."
    );
    for caveat in report.caveats {
        let _ = writeln!(out, "Note: {caveat}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use serde_json::{json, Value};
    use time::format_description::well_known::Rfc3339;
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-12-20 12:00:00 UTC);

    struct Fixture(tempfile::TempDir);

    impl Fixture {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn path(&self) -> PathBuf {
            self.0.path().join("collaboration-audit.ndjson")
        }

        fn current(&self, rows: &[Value]) {
            std::fs::write(self.path(), ndjson(rows)).unwrap();
        }

        fn previous(&self, rows: &[Value]) {
            std::fs::write(rotated_path(&self.path()), ndjson(rows)).unwrap();
        }

        fn report(&self, since: Duration, compare: Duration) -> Report {
            self.limited(since, compare, Limits::default())
        }

        fn limited(&self, since: Duration, compare: Duration, limits: Limits) -> Report {
            build(Some(&self.path()), true, NOW, since, compare, limits)
        }
    }

    fn ndjson(rows: &[Value]) -> String {
        rows.iter().fold(String::new(), |mut out, row| {
            writeln!(out, "{row}").unwrap();
            out
        })
    }

    fn stamp(at: OffsetDateTime) -> String {
        at.format(&Rfc3339).unwrap()
    }

    fn row(at: OffsetDateTime, operation: &str, ok: bool) -> Value {
        json!({"v": 1, "at": stamp(at), "operation": operation, "ok": ok})
    }

    fn coalesced(first: OffsetDateTime, at: OffsetDateTime, reads: u64) -> Value {
        let mut row = row(at, "decision_queue", true);
        row["first_at"] = json!(stamp(first));
        row["coalesced_reads"] = json!(reads);
        row
    }

    /// `calls` single calls spread evenly from `start` over `span`, of which
    /// the first `failed` failed.
    fn spread(start: OffsetDateTime, span: Duration, calls: i32, failed: i32) -> Vec<Value> {
        (0..calls)
            .map(|i| row(start + span * i / calls, "list", i >= failed))
            .collect()
    }

    fn verdict(report: &Report, metric: &str) -> Verdict {
        report
            .comparisons
            .iter()
            .find(|item| item.metric == metric)
            .unwrap()
            .verdict
    }

    fn close(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("a known value");
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }

    #[test]
    fn both_generations_count_logical_calls_per_hour() {
        let ledger = Fixture::new();
        // The oldest record is before the baseline, so both windows are spanned.
        ledger.previous(&[
            row(NOW - Duration::hours(40), "send", true),
            row(NOW - Duration::hours(20), "send", false),
        ]);
        let mut relayed = coalesced(NOW - Duration::minutes(64), NOW - Duration::minutes(60), 30);
        relayed["decision_relay"] = json!(true);
        // A non-UTC timestamp is the same instant.
        let mut offset = row(NOW, "list", true);
        offset["at"] = json!("2026-12-20T20:00:00+09:00");
        ledger.current(&[relayed, offset, row(NOW, "send", false)]);

        let report = ledger.report(Duration::hours(4), Duration::hours(24));
        assert_eq!(report.current.coverage, Coverage::Spanned);
        assert_eq!(report.baseline.coverage, Coverage::Spanned);
        let counts = report.current.counts.as_ref().unwrap();
        assert_eq!((counts.calls, counts.failed), (32, 1));
        assert_eq!((counts.queue_reads, counts.relay_declared), (30, 30));
        assert_eq!(counts.by_operation["send"].failed, 1);
        close(report.current.calls_per_hour, 8.0);
        close(report.current.queue_share, 30.0 / 32.0);
        let counts = report.baseline.counts.as_ref().unwrap();
        assert_eq!((counts.calls, counts.failed), (1, 1));
        close(report.baseline.calls_per_hour, 1.0 / 24.0);
        assert_eq!(
            serde_json::to_value(&report).unwrap()["current"]["start"],
            "2026-12-20T08:00:00Z"
        );
    }

    /// [`Row`] is a separate type: keep it in step with what tendd writes.
    #[test]
    fn lines_written_by_the_daemon_type_are_read() {
        let mut entry = tend::collaboration_audit::CollaborationAuditContext::new(
            CollaborationAuditOperation::DecisionQueue,
            tend::decision_queue::operator_origin(),
        )
        .finish(
            serde_json::from_value(json!({"client_kind": "cli", "origin_match": "matched"}))
                .unwrap(),
            None,
            None,
            Some(1),
            None,
        );
        entry.at = NOW - Duration::minutes(10);
        entry.first_at = Some(NOW - Duration::minutes(12));
        entry.coalesced_reads = Some(9);
        entry.decision_relay = true;
        let ledger = Fixture::new();
        ledger.current(&[serde_json::to_value(entry).unwrap()]);
        let report = ledger.report(Duration::hours(1), Duration::hours(1));
        assert_eq!(report.ledger.skipped_lines(), 0);
        let counts = report.current.counts.as_ref().unwrap();
        assert_eq!((counts.queue_reads, counts.relay_declared), (9, 9));
    }

    #[test]
    fn a_line_across_the_boundary_is_counted_once_and_disclosed() {
        let ledger = Fixture::new();
        let start = NOW - Duration::hours(1);
        ledger.current(&[
            row(NOW - Duration::hours(3), "list", true),
            coalesced(
                start - Duration::minutes(2),
                start + Duration::minutes(2),
                60,
            ),
        ]);
        let report = ledger.report(Duration::hours(1), Duration::hours(1));
        let current = report.current.counts.as_ref().unwrap();
        assert_eq!((current.calls, current.boundary_calls), (60, 60));
        assert_eq!(report.baseline.counts.as_ref().unwrap().calls, 0);
        assert!(render(&report, true).contains("60 boundary calls"));
    }

    #[test]
    fn conditional_counters_are_used_and_legacy_flags_never_extrapolated() {
        let ledger = Fixture::new();
        let at = NOW - Duration::minutes(5);
        let mut counted = coalesced(at, at, 10);
        counted["conditional_unchanged"] = json!(false);
        counted["conditional_samples"] = json!(8);
        counted["conditional_hits"] = json!(6);
        let mut legacy = coalesced(at, at, 20);
        legacy["conditional_unchanged"] = json!(true);
        let mut impossible = coalesced(at, at, 5);
        impossible["conditional_samples"] = json!(3);
        impossible["conditional_hits"] = json!(4);
        let mut half = coalesced(at, at, 7);
        half["conditional_samples"] = json!(7);
        let mut single = row(at, "decision_queue", true);
        single["conditional_unchanged"] = json!(true);
        let plain = row(at, "list", true);
        ledger.current(&[counted, legacy, impossible, half, single, plain]);

        let report = ledger.report(Duration::hours(1), Duration::hours(1));
        let conditional = &report.current.counts.as_ref().unwrap().conditional;
        assert_eq!((conditional.samples, conditional.hits), (9, 7));
        assert_eq!(conditional.unknown_calls, 32);
        close(report.current.conditional_hit_share, 7.0 / 9.0);
    }

    #[test]
    fn failed_queue_reads_are_polling_without_a_conditional_outcome() {
        let ledger = Fixture::new();
        let mut failed = row(NOW - Duration::minutes(5), "decision_queue", false);
        failed["conditional_unchanged"] = json!(true);
        ledger.current(&[failed]);
        let report = ledger.report(Duration::hours(1), Duration::hours(1));
        let counts = report.current.counts.as_ref().unwrap();
        assert_eq!((counts.queue_reads, counts.failed), (1, 1));
        assert_eq!(counts.conditional.samples, 0);
        assert_eq!(counts.conditional.unknown_calls, 0);
        assert_eq!(report.current.conditional_hit_share, None);
    }

    #[test]
    fn queue_outcomes_are_separate_from_mailbox_ones() {
        let ledger = Fixture::new();
        let at = NOW - Duration::minutes(5);
        // Mailbox reads that all changed would drag the overall share down.
        let mut rows: Vec<Value> = (0..10)
            .map(|_| {
                let mut read = row(at, "list", true);
                read["conditional_unchanged"] = json!(false);
                read
            })
            .collect();
        let mut local = coalesced(at, at, 12);
        local["conditional_samples"] = json!(10);
        local["conditional_hits"] = json!(9);
        let mut relayed = coalesced(at, at, 5);
        relayed["decision_relay"] = json!(true);
        relayed["conditional_samples"] = json!(4);
        relayed["conditional_hits"] = json!(1);
        let mut legacy = coalesced(at, at, 7);
        legacy["decision_relay"] = json!(true);
        legacy["conditional_unchanged"] = json!(true);
        let mut failed = row(at, "decision_queue", false);
        failed["decision_relay"] = json!(true);
        failed["conditional_unchanged"] = json!(true);
        rows.extend([local, relayed, legacy, failed]);
        ledger.current(&rows);

        let report = ledger.report(Duration::hours(1), Duration::hours(1));
        let encoded = serde_json::to_value(&report).unwrap();
        let counts = &encoded["current"]["counts"];
        // The overall fields keep their names and meaning.
        assert_eq!(
            counts["conditional"],
            json!({"samples": 24, "hits": 10, "unknown_calls": 7})
        );
        assert_eq!(
            counts["queue"],
            json!({
                "calls": 25,
                "failed": 1,
                "conditional": {"samples": 14, "hits": 10, "unknown_calls": 7},
                "no_outcome_calls": 3
            })
        );
        assert_eq!(
            counts["queue_relay_declared"],
            json!({
                "calls": 13,
                "failed": 1,
                "conditional": {"samples": 4, "hits": 1, "unknown_calls": 7},
                "no_outcome_calls": 1
            })
        );
        let current = &report.current;
        close(current.conditional_hit_share, 10.0 / 24.0);
        close(current.queue_unchanged_share, 10.0 / 14.0);
        close(current.queue_outcome_coverage, 14.0 / 24.0);
        close(current.queue_relay_declared_unchanged_share, 0.25);
        close(current.queue_relay_declared_outcome_coverage, 4.0 / 12.0);

        let text = render(&report, true);
        for line in [
            "queue: 25 reads, 1 failed; 10 unchanged / 14 known, 7 unknown coalesced, 3 no outcome",
            "relay-declared queue: 13 reads, 1 failed; 1 unchanged / 4 known, 7 unknown coalesced, 1 no outcome",
            "Unchanged is not free",
        ] {
            assert!(text.contains(line), "{line}\n{text}");
        }
        assert!(render(&report, false).contains("Unchanged queue reads are not free"));
    }

    #[test]
    fn queue_reads_without_samples_have_an_unknown_share() {
        let at = NOW - Duration::minutes(5);
        let mut mailbox = row(at, "list", true);
        mailbox["conditional_unchanged"] = json!(true);
        let mut legacy = coalesced(at, at, 20);
        legacy["conditional_unchanged"] = json!(true);
        let plain = row(at, "decision_queue", true);
        // (queue reads, coverage, unknown coalesced, no outcome)
        for (reads, coverage, unknown, no_outcome) in [
            (vec![], None, 0, 0),
            (vec![legacy], Some(0.0), 20, 0),
            (vec![plain], Some(0.0), 0, 1),
        ] {
            let ledger = Fixture::new();
            let mut rows = vec![mailbox.clone()];
            rows.extend(reads);
            ledger.current(&rows);
            let report = ledger.report(Duration::hours(1), Duration::hours(1));
            let current = &report.current;
            // A mailbox hit never stands in for a missing queue outcome.
            close(current.conditional_hit_share, 1.0);
            assert_eq!(current.queue_unchanged_share, None);
            assert_eq!(current.queue_outcome_coverage, coverage);
            assert_eq!(current.queue_relay_declared_outcome_coverage, None);
            let queue = &current.counts.as_ref().unwrap().queue;
            assert_eq!(queue.conditional.unknown_calls, unknown);
            assert_eq!(queue.no_outcome_calls, no_outcome);
            let text = render(&report, false);
            let shown = text
                .lines()
                .find(|line| line.trim_start().starts_with("queue unchanged"))
                .unwrap();
            assert!(shown.contains("unknown") && !shown.contains('%'), "{shown}");
        }
    }

    #[test]
    fn impossible_coalesced_lines_are_malformed_not_traffic() {
        let ledger = Fixture::new();
        let at = NOW - Duration::minutes(5);
        let mut failed = coalesced(at, at, 5_000);
        failed["ok"] = json!(false);
        let reversed = coalesced(at + Duration::minutes(1), at, 5_000);
        let mut text = coalesced(at, at, 1);
        text["coalesced_reads"] = json!("5000");
        ledger.current(&[
            coalesced(at, at, 3),
            coalesced(at, at, 0),
            failed,
            reversed,
            text,
        ]);
        let report = ledger.report(Duration::hours(1), Duration::hours(1));
        assert_eq!((report.ledger.lines, report.ledger.malformed_lines), (5, 4));
        let counts = report.current.counts.as_ref().unwrap();
        assert_eq!((counts.calls, counts.queue_reads, counts.failed), (3, 3, 0));
        assert_eq!(report.current.coverage, Coverage::Partial);
    }

    #[test]
    fn a_missing_ledger_is_unknown_not_zero() {
        let report = Fixture::new().report(Duration::hours(24), Duration::days(7));
        assert_eq!(report.ledger.current_file, FileState::Missing);
        assert_eq!(report.current.coverage, Coverage::Missing);
        let encoded = serde_json::to_value(&report).unwrap();
        assert_eq!(encoded["current"]["counts"], Value::Null);
        assert_eq!(encoded["current"]["calls_per_hour"], Value::Null);
        assert!(report
            .comparisons
            .iter()
            .all(|item| item.verdict == Verdict::Insufficient));
        let text = render(&report, false);
        assert!(text.contains("unknown, not zero"), "{text}");
        assert!(text.contains("current ledger file is missing"), "{text}");
    }

    #[test]
    fn a_partial_baseline_is_divided_by_its_retained_hours() {
        let ledger = Fixture::new();
        // Two days of a seven-day baseline, then a day at the same rate.
        ledger.current(&spread(NOW - Duration::days(3), Duration::days(3), 720, 0));
        let report = ledger.report(Duration::hours(24), Duration::days(7));
        assert_eq!(report.baseline.coverage, Coverage::Partial);
        close(Some(report.baseline.retained_hours), 48.0);
        close(report.baseline.calls_per_hour, 10.0);
        assert_eq!(
            verdict(&report, "non_queue_calls_per_hour"),
            Verdict::NotElevated
        );
        assert!(render(&report, false).contains("partial: 48.0 of 168.0 h"));
    }

    #[test]
    fn sparse_or_short_evidence_never_raises_a_signal() {
        // Ten failures against almost nothing.
        let sparse = Fixture::new();
        let mut rows = vec![row(NOW - Duration::days(9), "list", true)];
        rows.extend(spread(NOW - Duration::hours(2), Duration::hours(1), 20, 10));
        sparse.current(&rows);
        let report = sparse.report(Duration::hours(24), Duration::days(7));
        assert!(report
            .comparisons
            .iter()
            .all(|item| item.verdict == Verdict::Insufficient));

        // Plenty of calls, but the baseline keeps only two hours.
        let short = Fixture::new();
        let mut rows = spread(NOW - Duration::hours(26), Duration::hours(2), 200, 0);
        rows.extend(spread(
            NOW - Duration::hours(24),
            Duration::hours(24),
            9_000,
            900,
        ));
        short.current(&rows);
        let report = short.report(Duration::hours(24), Duration::days(7));
        assert_eq!(verdict(&report, "error_share"), Verdict::Insufficient);

        // A ledger a few minutes old has no meaningful hourly rate.
        let young = Fixture::new();
        young.current(&spread(
            NOW - Duration::minutes(3),
            Duration::minutes(2),
            50,
            0,
        ));
        let report = young.report(Duration::hours(24), Duration::days(7));
        assert_eq!(report.current.counts.as_ref().unwrap().calls, 50);
        assert_eq!(report.current.calls_per_hour, None);
    }

    #[test]
    fn sustained_growth_is_elevated() {
        let ledger = Fixture::new();
        let mut rows = spread(NOW - Duration::days(8), Duration::days(7), 1_680, 2);
        rows.extend(spread(
            NOW - Duration::hours(24),
            Duration::hours(24),
            720,
            72,
        ));
        for (hours_ago, reads) in [(100, 200), (10, 2_000)] {
            let at = NOW - Duration::hours(hours_ago);
            rows.push(coalesced(at, at, reads));
        }
        ledger.current(&rows);
        let report = ledger.report(Duration::hours(24), Duration::days(7));
        for item in &report.comparisons {
            assert_eq!(item.verdict, Verdict::Elevated, "{item:?}");
        }
        close(report.comparisons[0].ratio, 3.0);
        assert!(render(&report, false).contains("ELEVATED, 30.0 from 10.0"));
    }

    /// Thirty hours of 10 other calls an hour, with these queue reads in the
    /// last 10 hours and in the 20 before them.
    fn polling(current: u64, baseline: u64) -> Fixture {
        let ledger = Fixture::new();
        let mut rows = spread(NOW - Duration::hours(30), Duration::hours(30), 300, 0);
        for (hours_ago, reads) in [(15, baseline), (5, current)] {
            let at = NOW - Duration::hours(hours_ago);
            rows.push(coalesced(at, at, reads));
        }
        ledger.current(&rows);
        ledger
    }

    #[test]
    fn polling_growth_is_elevated_when_it_already_dominates() {
        let ledger = polling(2_500, 2_000);
        let report = ledger.report(Duration::hours(10), Duration::hours(20));
        close(report.baseline.queue_share, 2_000.0 / 2_200.0);
        close(report.current.queue_share, 2_500.0 / 2_600.0);
        let rate = report
            .comparisons
            .iter()
            .find(|item| item.metric == "queue_reads_per_hour")
            .unwrap();
        assert_eq!((rate.verdict, rate.reason), (Verdict::Elevated, None));
        close(rate.current, 250.0);
        close(rate.baseline, 100.0);
        close(rate.ratio, 2.5);
        // Only the polling itself is reported.
        for metric in ["queue_share", "non_queue_calls_per_hour", "error_share"] {
            assert_eq!(verdict(&report, metric), Verdict::NotElevated, "{metric}");
        }
        let text = render(&report, false);
        assert!(text.contains("ELEVATED, 250.0 from 100.0"), "{text}");

        // The same ledger, with only half the baseline window retained.
        let report = ledger.report(Duration::hours(20), Duration::hours(20));
        assert_eq!(
            verdict(&report, "queue_reads_per_hour"),
            Verdict::Insufficient
        );
    }

    #[test]
    fn polling_growth_needs_twice_the_rate_and_enough_reads() {
        for (current, baseline, expected) in [
            (2_000, 2_000, Verdict::Elevated),
            (1_999, 2_000, Verdict::NotElevated),
            (100, 100, Verdict::Elevated),
            (99, 100, Verdict::Insufficient),
            (2_500, 99, Verdict::Insufficient),
        ] {
            let report =
                polling(current, baseline).report(Duration::hours(10), Duration::hours(20));
            assert_eq!(
                verdict(&report, "queue_reads_per_hour"),
                expected,
                "{current} reads against {baseline}"
            );
        }
    }

    #[test]
    fn newly_recorded_queue_reads_are_not_growth() {
        let ledger = Fixture::new();
        let mut rows = spread(NOW - Duration::days(8), Duration::days(8), 1_920, 0);
        let at = NOW - Duration::hours(2);
        rows.push(coalesced(at, at, 5_000));
        ledger.current(&rows);
        let report = ledger.report(Duration::hours(24), Duration::days(7));
        assert_eq!(verdict(&report, "queue_share"), Verdict::Insufficient);
        assert_eq!(
            verdict(&report, "queue_reads_per_hour"),
            Verdict::Insufficient
        );
        assert_eq!(
            verdict(&report, "non_queue_calls_per_hour"),
            Verdict::NotElevated
        );
    }

    #[test]
    fn damaged_lines_are_counted_and_downgrade_coverage() {
        let ledger = Fixture::new();
        let mut newer = row(NOW, "list", true);
        newer["v"] = json!(2);
        let mut bytes = ndjson(&[row(NOW - Duration::hours(5), "list", true), newer]);
        bytes.push_str("not json\n");
        bytes.push_str(&"x".repeat(5_000));
        bytes.push('\n');
        bytes.push_str(&ndjson(&[
            row(NOW, "list", true),
            row(NOW + Duration::hours(1), "list", true),
        ]));
        bytes.push_str(r#"{"v":1,"at":"2026-"#);
        std::fs::write(ledger.path(), bytes).unwrap();
        let limits = Limits {
            line_bytes: 1_000,
            ..Limits::default()
        };
        let report = ledger.limited(Duration::hours(1), Duration::hours(1), limits);
        let read = &report.ledger;
        assert_eq!((read.lines, read.skipped_lines()), (7, 3));
        assert_eq!(
            (
                read.malformed_lines,
                read.oversized_lines,
                read.unsupported_version_lines
            ),
            (1, 1, 1)
        );
        assert_eq!(read.incomplete_last_lines, 1);
        assert_eq!(read.records_after_report_time, 1);
        // The line after the oversized one is still read.
        assert_eq!(report.current.counts.as_ref().unwrap().calls, 1);
        assert_eq!(report.current.coverage, Coverage::Partial);
        assert!(render(&report, false).contains("Skipped 3 of 7"));
    }

    #[test]
    fn an_oversized_file_is_read_from_its_tail_without_a_hidden_hole() {
        let ledger = Fixture::new();
        ledger.previous(&[row(NOW - Duration::hours(9), "send", true)]);
        let rows = spread(NOW - Duration::hours(4), Duration::hours(4), 40, 0);
        ledger.current(&rows);
        let limits = Limits {
            // Ten whole lines plus part of the one before, which is dropped.
            file_bytes: ndjson(&rows[30..]).len() as u64 + 5,
            ..Limits::default()
        };
        let report = ledger.limited(Duration::hours(4), Duration::hours(4), limits);
        assert_eq!(report.ledger.current_file, FileState::ReadTail);
        assert_eq!(report.ledger.previous_file, FileState::NotRead);
        assert_eq!(report.ledger.malformed_lines, 0);
        assert_eq!(report.current.counts.as_ref().unwrap().calls, 10);
        assert_eq!(report.current.coverage, Coverage::Partial);
        assert_eq!(report.baseline.coverage, Coverage::Missing);
    }

    #[test]
    fn an_unreadable_generation_blocks_every_verdict() {
        let ledger = Fixture::new();
        ledger.previous(&spread(
            NOW - Duration::hours(48),
            Duration::hours(48),
            960,
            0,
        ));
        std::fs::create_dir(ledger.path()).unwrap();
        let report = ledger.report(Duration::hours(24), Duration::hours(24));
        assert_eq!(report.ledger.current_file, FileState::Unreadable);
        assert_eq!(report.current.coverage, Coverage::Partial);
        assert!(report
            .comparisons
            .iter()
            .all(|item| item.verdict == Verdict::Insufficient));
    }

    #[test]
    fn output_never_carries_identities_text_or_paths() {
        let ledger = Fixture::new();
        let mut secret = row(NOW - Duration::minutes(30), "SECRET-operation", false);
        for field in ["target", "request_id", "represented_session_id", "error"] {
            secret[field] = json!("SECRET-value");
        }
        secret["actor"] = json!({"client_kind": "cli", "executable": "/SECRET/bin"});
        secret["via_fleet"] = json!({"controller": "SECRET", "actor": "SECRET", "surface": "x"});
        ledger.current(&[secret]);
        let report = ledger.report(Duration::hours(1), Duration::hours(1));
        let counts = report.current.counts.as_ref().unwrap();
        assert_eq!(counts.by_operation["other"].failed, 1);
        let directory = ledger.0.path().to_string_lossy().into_owned();
        for output in [
            render(&report, true),
            serde_json::to_string(&report).unwrap(),
        ] {
            assert!(!output.contains("SECRET"), "{output}");
            assert!(!output.contains(&directory), "{output}");
        }
    }

    #[test]
    fn windows_parse_and_reject_unusable_values() {
        assert_eq!(parse_window("90m"), Ok(Duration::minutes(90)));
        assert_eq!(parse_window("2w"), Ok(Duration::weeks(2)));
        for bad in [
            "",
            "h",
            "0h",
            "-1h",
            "1.5h",
            "24",
            "7y",
            "1시",
            "367d",
            "4294967295w",
        ] {
            assert!(parse_window(bad).is_err(), "{bad}");
        }
        let args = crate::Args::try_parse_from(["tend", "health"]).unwrap();
        let Some(crate::Cmd::Health(args)) = args.cmd else {
            panic!("`tend health` must parse");
        };
        assert_eq!(args.since, Duration::hours(24));
        assert_eq!(args.compare, Duration::days(7));
        assert!(!args.explain && !args.json);
    }
}
