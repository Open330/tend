//! Read the tree comparison attached to one review, on the host that holds it.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::dashboard::work_store::SharedWorkStore;
use crate::decision::Evidence;
use crate::fleet::{FleetHostState, FleetOperation, FleetRuntime, HostAccessMode};
use crate::review::{ReviewError, ReviewStore, ReviewTarget};
use crate::work::WorkCheckout;

pub mod filed;

pub const CAPABILITY: &str = "review_evidence_diff_v1";
const PATCH_BYTES: usize = 96 * 1024;
/// What is read past [`PATCH_BYTES`] before the patch is bounded: more than
/// any external id is long, so a word naming one across the bound is read
/// whole when the bound is placed ([`bound_patch`]).
const PATCH_LOOKAHEAD: usize = 1024;
const METADATA_BYTES: usize = 512 * 1024;
const FILE_LIMIT: usize = 200;
// Leave room for quoting and the fixed arguments on Windows.
const PRIVATE_PATHSPEC_BYTES: usize = 8 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(4);
static GIT_READS: Semaphore = Semaphore::const_new(2);

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ReviewEvidenceDiff {
    pub review_id: String,
    pub host: String,
    #[serde(flatten)]
    pub evidence: DiffStatus,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DiffStatus {
    Available {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        patch_digest: Option<String>,
        base_revision: String,
        revision: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout_name: Option<String>,
        summary: DiffSummary,
        files: Vec<DiffFile>,
        files_omitted: usize,
        private_paths_omitted: usize,
        diff: String,
        truncated: bool,
    },
    Unavailable {
        /// For a filed incomplete capture, the number of private baseline paths omitted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        private_paths_omitted: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changed_private_paths: Option<usize>,
        reason: Reason,
        message: String,
    },
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct DiffSummary {
    pub files: usize,
    pub added: u64,
    pub deleted: u64,
    pub binary: usize,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DiffFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: char,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    ReviewNotFound,
    StoreUnavailable,
    NoCheckoutRecord,
    NoStartSnapshot,
    NoBaseCommit,
    NotFromTask,
    PrivateBaselineUnavailable,
    DirtyPathsChanged,
    NoRevision,
    CheckoutMissing,
    RevisionMissing,
    NotGit,
    TooLarge,
    SnapshotFailed,
    HostUnreachable,
    Unsupported,
    TimedOut,
    SourceMismatch,
    Busy,
    DiffFailed,
}

impl Reason {
    fn evidence_message(self, private: Option<usize>, overlap: Option<usize>) -> String {
        if let Some(count) = private {
            let mut message = format!(
                "Patch incomplete: {} Omitted: the task patch.",
                self.message()
            );
            if let Some(changed) = overlap {
                use std::fmt::Write as _;
                let _ = write!(
                    message,
                    " Paths edited both before and during the task: {changed}."
                );
            }
            if count > 0 {
                use std::fmt::Write as _;
                let _ = write!(message, " {count} paths already had changes at task start.");
            }
            message
        } else if matches!(
            self,
            Self::NoStartSnapshot | Self::NoCheckoutRecord | Self::NoRevision | Self::NoBaseCommit
        ) {
            format!("No bound patch. {}", self.message())
        } else {
            self.message().into()
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::ReviewNotFound => "The source host has no review with this ID.",
            Self::StoreUnavailable => "The source host could not read its review store.",
            Self::NoCheckoutRecord => "This review has no recorded task checkout.",
            Self::NoStartSnapshot => "The task has no recorded starting snapshot.",
            Self::NoBaseCommit => "The task has no committed Git baseline to verify.",
            Self::NotFromTask => {
                "The result commit does not descend from the task's starting commit."
            }
            Self::PrivateBaselineUnavailable => {
                "The source host could not safely exclude private changes in the starting snapshot."
            }
            Self::DirtyPathsChanged => "Task edits overlap pre-existing changes.",
            Self::NoRevision => "This review does not specify one full Git commit ID.",
            Self::CheckoutMissing => "The recorded checkout is missing or inaccessible.",
            Self::RevisionMissing => "A recorded commit is missing from the checkout.",
            Self::NotGit => "The recorded folder is no longer a Git checkout.",
            Self::SnapshotFailed => "The task checkout could not be safely captured. File a fresh result after checking the checkout.",
            Self::TooLarge => "The diff exceeds the capture limits (96 KiB of patch, 200 files, 512 KiB of metadata or 4 MiB of path records).",
            Self::HostUnreachable => "The source host could not be reached.",
            Self::Unsupported => "Upgrade Tend on the source host to open this diff.",
            Self::TimedOut => "The source host exceeded the 4-second diff deadline.",
            Self::SourceMismatch => {
                "The source host returned an invalid or mismatched review diff."
            }
            Self::Busy => "The source host is already reading diffs. Try again.",
            Self::DiffFailed => "Git could not generate the diff on the source host.",
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("The source host is observe-only.")]
pub(crate) struct ScopeDenied;

pub(crate) async fn fetch(
    reviews: &ReviewStore,
    work_store: &SharedWorkStore,
    fleet: Option<&FleetRuntime>,
    review_id: String,
    host: Option<&str>,
) -> Result<ReviewEvidenceDiff, ScopeDenied> {
    let hosts = match fleet {
        Some(fleet) => fleet.store.snapshot_selected(None).await.hosts,
        None => Vec::new(),
    };
    let Some(alias) = crate::fleet_decisions::remote_alias(host, &hosts) else {
        let evidence = read(reviews, work_store, &review_id).await;
        return Ok(result(
            review_id,
            crate::fleet_decisions::local_alias(&hosts),
            evidence,
        ));
    };
    let evidence = match hosts.iter().find(|host| !host.local && host.alias == alias) {
        Some(host) if host.mode != HostAccessMode::Control => return Err(ScopeDenied),
        Some(host)
            if matches!(
                host.state,
                FleetHostState::Online | FleetHostState::Degraded
            ) =>
        {
            if host.capabilities.iter().any(|cap| cap == CAPABILITY) {
                let command = FleetOperation::ReviewEvidenceDiff {
                    review_id: review_id.clone(),
                };
                let remote = async {
                    fleet?
                        .execute(alias, command, Duration::from_secs(7))
                        .await
                        .ok()
                };
                match tokio::time::timeout(Duration::from_secs(6), remote).await {
                    Ok(Some(response)) if response.accepted => {
                        match response.review_evidence_diff {
                            Some(mut response) if valid_response(&response, &review_id) => {
                                alias.clone_into(&mut response.host);
                                if let DiffStatus::Unavailable {
                                    reason,
                                    message,
                                    private_paths_omitted,
                                    changed_private_paths,
                                } = &mut response.evidence
                                {
                                    *message = reason.evidence_message(
                                        *private_paths_omitted,
                                        *changed_private_paths,
                                    );
                                }
                                return Ok(*response);
                            }
                            _ => Err(Reason::SourceMismatch),
                        }
                    }
                    Ok(_) => Err(Reason::HostUnreachable),
                    Err(_) => Err(Reason::TimedOut),
                }
            } else {
                Err(Reason::Unsupported)
            }
        }
        _ => Err(Reason::HostUnreachable),
    };
    Ok(result(review_id, alias.to_owned(), evidence))
}

fn valid_response(response: &ReviewEvidenceDiff, review_id: &str) -> bool {
    if response.review_id != review_id {
        return false;
    }
    let DiffStatus::Available {
        base_revision,
        revision,
        patch_digest,
        summary,
        files,
        files_omitted,
        diff,
        ..
    } = &response.evidence
    else {
        return true;
    };
    if patch_digest
        .as_ref()
        .is_some_and(|v| v.len() != 64 || !full_oid(v))
        || !full_oid(base_revision)
        || !full_oid(revision)
        || diff.len() > PATCH_BYTES
        || files.len() > FILE_LIMIT
        || summary.binary > summary.files
        || summary.files.checked_sub(files.len()) != Some(*files_omitted)
    {
        return false;
    }
    let mut visible = DiffSummary::default();
    let mut path_bytes = 0;
    for file in files {
        path_bytes += file.path.len() + file.old_path.as_ref().map_or(0, String::len);

        if path_bytes > METADATA_BYTES * 3
            || file.path.is_empty()
            || !matches!(file.status, 'A' | 'D' | 'M' | 'R')
            || (file.status == 'R') != file.old_path.as_ref().is_some_and(|path| !path.is_empty())
        {
            return false;
        }
        match (file.added, file.deleted) {
            (Some(added), Some(deleted)) => {
                let Some(added) = visible.added.checked_add(added) else {
                    return false;
                };
                let Some(deleted) = visible.deleted.checked_add(deleted) else {
                    return false;
                };
                visible.added = added;
                visible.deleted = deleted;
            }
            (None, None) => visible.binary += 1,
            _ => return false,
        }
    }
    visible.added <= summary.added
        && visible.deleted <= summary.deleted
        && visible.binary <= summary.binary
        && (*files_omitted != 0
            || (visible.added == summary.added
                && visible.deleted == summary.deleted
                && visible.binary == summary.binary))
}

fn result(
    review_id: String,
    host: String,
    evidence: Result<DiffStatus, Reason>,
) -> ReviewEvidenceDiff {
    ReviewEvidenceDiff {
        review_id,
        host,
        evidence: evidence.unwrap_or_else(|reason| DiffStatus::Unavailable {
            private_paths_omitted: None,
            changed_private_paths: None,
            reason,
            message: reason.evidence_message(None, None),
        }),
    }
}

async fn read(
    reviews: &ReviewStore,
    work_store: &SharedWorkStore,
    review_id: &str,
) -> Result<DiffStatus, Reason> {
    let item = reviews
        .get(review_id.to_owned())
        .await
        .map_err(|error| match error {
            ReviewError::NotFound(_) => Reason::ReviewNotFound,
            _ => Reason::StoreUnavailable,
        })?;
    if let Some(filed) = reviews
        .filed_patch(review_id.to_owned())
        .await
        .map_err(|_| Reason::StoreUnavailable)?
    {
        return Ok(filed);
    }
    let ReviewTarget::Work {
        workspace, work, ..
    } = item.target
    else {
        return Err(Reason::NoCheckoutRecord);
    };
    let checkout = work_store
        .lock()
        .await
        .get(&crate::work::WorkIdentity::new(workspace, work))
        .and_then(|work| work.plan?.checkout)
        .ok_or(Reason::NoCheckoutRecord)?;
    let base = checkout
        .start_snapshot
        .as_deref()
        .filter(|oid| full_oid(oid))
        .ok_or(Reason::NoStartSnapshot)?
        .to_ascii_lowercase();
    let mut revisions = item
        .decision
        .iter()
        .flat_map(|decision| &decision.evidence)
        .filter_map(|e| match e {
            Evidence::Commit { sha, .. } if full_oid(sha) => Some(sha.to_ascii_lowercase()),
            _ => None,
        });
    let revision = revisions.next().ok_or(Reason::NoRevision)?;
    if revisions.any(|oid| oid != revision) {
        return Err(Reason::NoRevision);
    }
    let _permit = GIT_READS.try_acquire().map_err(|_| Reason::Busy)?;
    tokio::time::timeout(GIT_TIMEOUT, compare(&checkout, base, revision))
        .await
        .map_err(|_| Reason::TimedOut)?
}

fn full_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn compare(
    checkout: &WorkCheckout,
    base_revision: String,
    revision: String,
) -> Result<DiffStatus, Reason> {
    let root = checkout_root(checkout).await?;
    let path = root.as_path();
    let committed = checkout
        .base_commit
        .as_deref()
        .filter(|oid| full_oid(oid))
        .ok_or(Reason::NoBaseCommit)?;
    for oid in [base_revision.as_str(), revision.as_str(), committed] {
        // ^{commit} requires a commit, and the identity check also refuses a
        // tag object or a ref whose name happens to look like a complete OID.
        let object = format!("{oid}^{{commit}}");
        let (resolved, _) = git(
            path,
            &["rev-parse", "--verify", "--end-of-options", &object],
            128,
            Reason::RevisionMissing,
        )
        .await?;
        if !String::from_utf8_lossy(&resolved)
            .trim()
            .eq_ignore_ascii_case(oid)
        {
            return Err(Reason::RevisionMissing);
        }
    }
    git(
        path,
        &["merge-base", "--is-ancestor", committed, &revision],
        128,
        Reason::NotFromTask,
    )
    .await?;
    let excludes = private_paths(path, committed, &base_revision).await?;
    render(checkout, path, base_revision, revision, &excludes, &[]).await
}

async fn render(
    checkout: &WorkCheckout,
    path: &Path,
    base_revision: String,
    revision: String,
    excludes: &[String],
    env: &[(&str, &std::ffi::OsStr)],
) -> Result<DiffStatus, Reason> {
    let (metadata, too_large) = comparison(
        path,
        &base_revision,
        &revision,
        &["--raw", "--numstat", "-z"],
        excludes,
        METADATA_BYTES,
        env,
    )
    .await?;
    if too_large {
        return Err(Reason::TooLarge);
    }
    let (summary, files) = summarize(&metadata).ok_or(Reason::DiffFailed)?;
    let files_omitted = summary.files - files.len();
    let (patch_bytes, mut truncated) = comparison(
        path,
        &base_revision,
        &revision,
        &["--patch", "--unified=3", "--binary", "--full-index"],
        excludes,
        PATCH_BYTES + PATCH_LOOKAHEAD,
        env,
    )
    .await?;
    if !env.is_empty() && std::str::from_utf8(&patch_bytes).is_err() {
        return Err(Reason::SnapshotFailed);
    }
    let mut diff = String::from_utf8_lossy(&patch_bytes).into_owned();
    truncated |= bound_patch(&mut diff);
    Ok(DiffStatus::Available {
        patch_digest: None,
        base_revision,
        revision,
        checkout_name: Path::new(&checkout.path)
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned),
        summary,
        files,
        files_omitted,
        private_paths_omitted: excludes.len(),
        diff,
        truncated,
    })
}

async fn checkout_root(checkout: &WorkCheckout) -> Result<std::path::PathBuf, Reason> {
    let path = Path::new(&checkout.path);
    if !path.is_absolute() || !tokio::fs::metadata(path).await.is_ok_and(|m| m.is_dir()) {
        return Err(Reason::CheckoutMissing);
    }
    // Worktree mode preserves the selected subdirectory beneath the new
    // checkout root. Pin discovery to that root so a replaced .git entry
    // cannot silently make an enclosing repository the source.
    let source = checkout.source.as_deref().ok_or(Reason::NotGit)?;
    let selected = Path::new(&checkout.selected);
    let prefix = selected.strip_prefix(source).map_err(|_| Reason::NotGit)?;
    let path = path
        .ancestors()
        .nth(prefix.components().count())
        .ok_or(Reason::NotGit)?;
    let actual = tokio::fs::canonicalize(path)
        .await
        .map_err(|_| Reason::CheckoutMissing)?;
    let (toplevel, too_long) = git(
        path,
        &["rev-parse", "--show-toplevel"],
        8192,
        Reason::NotGit,
    )
    .await?;
    let toplevel = std::str::from_utf8(&toplevel).map_err(|_| Reason::NotGit)?;
    let toplevel = toplevel.strip_suffix('\n').unwrap_or(toplevel);
    let declared = tokio::fs::canonicalize(toplevel)
        .await
        .map_err(|_| Reason::NotGit)?;
    if too_long || actual != declared {
        return Err(Reason::NotGit);
    }
    Ok(actual)
}

async fn private_paths(
    path: &Path,
    committed: &str,
    snapshot: &str,
) -> Result<Vec<String>, Reason> {
    if snapshot.eq_ignore_ascii_case(committed) {
        return Ok(Vec::new());
    }
    // Starting snapshots can include the user's uncommitted content. Omit
    // every path that differed from the committed start. Git applies the
    // exclusions before rename detection, protecting hunks and path names.
    let (paths, truncated) = git(
        path,
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            "--no-renames",
            "--no-relative",
            "--ignore-submodules=dirty",
            "-z",
            committed,
            snapshot,
            "--",
        ],
        PRIVATE_PATHSPEC_BYTES,
        Reason::PrivateBaselineUnavailable,
    )
    .await?;
    if truncated {
        return Err(Reason::PrivateBaselineUnavailable);
    }
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let paths = paths
        .strip_suffix(&[0])
        .ok_or(Reason::PrivateBaselineUnavailable)?;
    let mut excludes = Vec::new();
    let mut bytes = 0;
    for name in paths.split(|b| *b == 0) {
        let name = std::str::from_utf8(name).map_err(|_| Reason::PrivateBaselineUnavailable)?;
        if name.is_empty() {
            return Err(Reason::PrivateBaselineUnavailable);
        }
        let literal = format!(":(exclude,literal){name}");
        bytes += literal.len() + 1;
        if bytes > PRIVATE_PATHSPEC_BYTES {
            return Err(Reason::PrivateBaselineUnavailable);
        }
        excludes.push(literal);
    }
    Ok(excludes)
}

async fn comparison(
    path: &Path,
    base: &str,
    revision: &str,
    mode: &[&str],
    excludes: &[String],
    limit: usize,
    env: &[(&str, &std::ffi::OsStr)],
) -> Result<(Vec<u8>, bool), Reason> {
    let mut args = vec![
        "diff-tree",
        "-r",
        "--no-commit-id",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--submodule=short",
        "--ignore-submodules=dirty",
        "--find-renames",
        "-l200",
        "--no-relative",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ];
    args.extend_from_slice(mode);
    args.extend_from_slice(&[base, revision, "--"]);
    args.extend(excludes.iter().map(String::as_str));
    git_env(path, &args, limit, Reason::DiffFailed, env).await
}

async fn git(
    path: &Path,
    args: &[&str],
    limit: usize,
    failure: Reason,
) -> Result<(Vec<u8>, bool), Reason> {
    git_env(path, args, limit, failure, &[]).await
}

async fn git_env(
    path: &Path,
    args: &[&str],
    limit: usize,
    failure: Reason,
    env: &[(&str, &std::ffi::OsStr)],
) -> Result<(Vec<u8>, bool), Reason> {
    let mut command = Command::new("git");
    // Ignore repository overrides inherited by the daemon. Git may read
    // local configuration, but the chosen plumbing commands never run hooks,
    // helpers, textconv, or external diff drivers, including on partial clones.
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    // File discovery uses the owner's global excludes (including core.excludesFile).
    // Every command that can stage or transform content runs in an isolated Git dir.
    if args.first() != Some(&"ls-files") {
        command.env("GIT_CONFIG_GLOBAL", null);
    }
    let mut child = command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_GRAFT_FILE", null)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .envs(env.iter().copied())
        .args([
            "--no-pager",
            "--no-replace-objects",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.bigFileThreshold=1m",
        ])
        .arg("-C")
        .arg(path)
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| Reason::DiffFailed)?;
    let stdout = child.stdout.take().ok_or(Reason::DiffFailed)?;
    let mut bytes = Vec::new();
    stdout
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Reason::DiffFailed)?;
    if bytes.len() > limit {
        let _ = child.kill().await;
        bytes.truncate(limit);
        return Ok((bytes, true));
    }
    if !child.wait().await.is_ok_and(|status| status.success()) {
        return Err(failure);
    }
    Ok((bytes, false))
}

fn summarize(metadata: &[u8]) -> Option<(DiffSummary, Vec<DiffFile>)> {
    let mut records = metadata.split(|b| *b == 0).peekable();
    let mut raw_files = Vec::new();
    while records
        .peek()
        .is_some_and(|record| record.starts_with(b":"))
    {
        let header = records.next()?;
        let status = match *header.split(|b| *b == b' ').next_back()?.first()? {
            b'A' => 'A',
            b'D' => 'D',
            b'R' => 'R',
            b'M' | b'T' => 'M',
            _ => return None,
        };
        let first_path = records.next()?;
        let (path, old_path) = if status == 'R' {
            (records.next()?, Some(first_path))
        } else {
            (first_path, None)
        };
        raw_files.push((path, old_path, status));
    }
    let mut summary = DiffSummary::default();
    let mut files = Vec::new();
    for (path, old_path, status) in raw_files {
        let mut stat = records.next()?.splitn(3, |b| *b == b'\t');
        let added = stat.next()?;
        let deleted = stat.next()?;
        let (added, deleted) = if added == b"-" && deleted == b"-" {
            (None, None)
        } else {
            (Some(count(added)?), Some(count(deleted)?))
        };
        let name = stat.next()?;
        if let Some(old_path) = old_path {
            if !name.is_empty() || records.next()? != old_path || records.next()? != path {
                return None;
            }
        } else if name != path {
            return None;
        }
        summary.files += 1;
        summary.added = summary.added.checked_add(added.unwrap_or(0))?;
        summary.deleted = summary.deleted.checked_add(deleted.unwrap_or(0))?;
        summary.binary += usize::from(added.is_none());
        if files.len() < FILE_LIMIT {
            files.push(DiffFile {
                path: String::from_utf8_lossy(path).into_owned(),
                old_path: old_path.map(|path| String::from_utf8_lossy(path).into_owned()),
                status,
                added,
                deleted,
            });
        }
    }
    (records.next()? == b"" && records.next().is_none()).then_some((summary, files))
}

fn count(bytes: &[u8]) -> Option<u64> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

/// `diff` cut to [`PATCH_BYTES`] at a character boundary, never inside a
/// word naming an external id (a paired device reads the diff redacted,
/// and a few hex digits left at the cut are no shape the redactor knows);
/// whether it was cut.
fn bound_patch(diff: &mut String) -> bool {
    if diff.len() <= PATCH_BYTES {
        return false;
    }
    let mut boundary = PATCH_BYTES;
    while !diff.is_char_boundary(boundary) {
        boundary -= 1;
    }
    let boundary = crate::collaboration::redact::shape_safe_end(diff, boundary);
    diff.truncate(boundary);
    true
}

/// A diff line's side (`+`, `-` or ` `) and text, or `None` for a header
/// or any other line.
fn diff_content(line: &str) -> Option<(char, &str)> {
    if line.starts_with("+++ ") || line.starts_with("--- ") {
        return None;
    }
    let side = line
        .chars()
        .next()
        .filter(|c| matches!(c, '+' | '-' | ' '))?;
    Some((side, &line[1..]))
}

/// A review diff as a paired device reads it. Each file's section whose old
/// side (context and removed lines) or new side (context and added lines),
/// each line's `+`, `-` or ` ` taken off, holds an external wake prompt
/// anywhere ([`crate::collaboration::holds_external_wake`]) reads as its
/// `diff --git` line and
/// [`crate::collaboration::redact::PLACEHOLDER`], nothing of its content.
/// So does every binary section (`GIT binary patch` data or `Binary files`,
/// which no text line shows). When the diff is `truncated`, its last
/// section reads as the placeholder alone, its `diff --git` line too: the
/// bound may have cut a wake's or an id's line, the header's path
/// included, and what is left of it is no shape the classifier or the
/// redactor knows. No
/// `index` line (blob digests of the content) is kept, and a hunk header
/// keeps only its ranges (its suffix is source text from above the hunk,
/// on neither side). The operator reads
/// the diff as it is.
#[must_use]
pub fn device_diff(diff: &str, truncated: bool) -> String {
    let mut sections: Vec<Vec<&str>> = vec![Vec::new()];
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            sections.push(Vec::new());
        }
        if let Some(section) = sections.last_mut() {
            section.push(line);
        }
    }
    sections.retain(|section| !section.is_empty());
    let last = sections.len().saturating_sub(1);
    let mut out = String::with_capacity(diff.len());
    for (at, section) in sections.into_iter().enumerate() {
        let side = |keep: char| -> String {
            section
                .iter()
                .filter_map(|line| diff_content(line.trim_end_matches('\n')))
                .filter(|(side, _)| *side == ' ' || *side == keep)
                .map(|(_, text)| text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let binary = section
            .iter()
            .any(|line| line.starts_with("GIT binary patch") || line.starts_with("Binary files "));
        // The bound may have cut the last section's own `diff --git` line
        // (an id in a path cut short): that section goes whole.
        if truncated && at == last {
            out.push_str(crate::collaboration::redact::PLACEHOLDER);
            out.push('\n');
            continue;
        }
        if binary
            || crate::collaboration::holds_external_wake(&side('-'))
            || crate::collaboration::holds_external_wake(&side('+'))
        {
            if let Some(header) = section
                .first()
                .filter(|line| line.starts_with("diff --git "))
            {
                out.push_str(header);
                if !header.ends_with('\n') {
                    out.push('\n');
                }
            }
            out.push_str(crate::collaboration::redact::PLACEHOLDER);
            out.push('\n');
            continue;
        }
        for line in section {
            if line.starts_with("index ") {
                continue;
            }
            // A hunk header's suffix is source text git copied from above
            // the hunk, on neither side: only its ranges are kept.
            if let Some(ranges) = line
                .strip_prefix("@@ ")
                .and_then(|rest| rest.find(" @@"))
                .map(|end| &line[..end + 6])
            {
                out.push_str(ranges);
                out.push('\n');
                continue;
            }
            out.push_str(line);
        }
    }
    out
}

/// Review evidence's diff as a paired device reads it ([`device_diff`]).
/// The reader projection and then [`device_ids`] follow, on the response.
pub fn project_for_device(evidence: &mut DiffStatus) {
    if let DiffStatus::Available {
        diff, truncated, ..
    } = evidence
    {
        *diff = device_diff(diff, *truncated);
    }
}

/// The Git tree id (`revision`) and patch digest (`patch_digest`) of review
/// evidence a paired device reads, which would confirm the whole content
/// including what its diff hides, each replaced by a SHA-256 of the `diff`
/// in `value` as sent, after every projection of its text. Evidence with no
/// filed patch keeps no digest. Nothing a device sends back to decide
/// carries them (a decision names the item's `generation`).
pub fn device_ids(value: &mut serde_json::Value) {
    use sha2::{Digest, Sha256};
    let Some(object) = value.as_object_mut() else {
        return;
    };
    let Some(diff) = object.get("diff").and_then(serde_json::Value::as_str) else {
        return;
    };
    let shown = format!("{:x}", Sha256::digest(diff.as_bytes()));
    if object
        .get("patch_digest")
        .is_some_and(|digest| !digest.is_null())
    {
        object.insert("patch_digest".into(), shown.clone().into());
    }
    object.insert("revision".into(), shown.into());
}

#[cfg(test)]
mod tests {
    /// A recorded external wake inside a patch: added after its headers, or
    /// edited (its lines split across context, removed and added lines,
    /// none of which alone reads as one). A device reads each such file's
    /// section as its `diff --git` line and the placeholder; another file's
    /// section stays, without its `index` line (blob digests).
    #[test]
    fn a_devices_diff_never_shows_a_recorded_wake() {
        let mark = crate::collaboration::EXTERNAL_NOTICE_MARK;
        let wake = format!(
            "[tend] Update on your delegated work\nmuse says: the vendor list is private\n@muse{mark}1 new update(s) on your assignment."
        );
        assert!(crate::collaboration::external_wake_prompt(&wake));
        let added: Vec<String> = wake.lines().map(|line| format!("+{line}")).collect();
        let other = "diff --git a/ok b/ok\nindex 1111111..2222222 100644\n--- a/ok\n+++ b/ok\n@@ -1 +1 @@\n-old\n+new\n";
        let diff = format!(
            "diff --git a/log b/log\nindex 822cc2f..0000000 100644\n--- a/log\n+++ b/log\n@@ -0,0 +1,3 @@\n{}\n{other}",
            added.join("\n")
        );
        let shown = super::device_diff(&diff, false);
        assert!(
            !shown.contains("vendor") && !shown.contains("muse"),
            "{shown}"
        );
        assert!(
            !shown.contains("822cc2f") && !shown.contains("index "),
            "{shown}"
        );
        assert!(
            shown.starts_with("diff --git a/log b/log\n[external]\ndiff --git a/ok b/ok\n"),
            "{shown}"
        );
        assert!(
            shown.ends_with("--- a/ok\n+++ b/ok\n@@ -1 +1 @@\n-old\n+new\n"),
            "{shown}"
        );
        // An edit of a recorded wake: its first line kept as context, the
        // participant's words changed, the mark's line without a newline.
        let edited = format!(
            "diff --git a/log b/log\n--- a/log\n+++ b/log\n@@ -1,3 +1,3 @@\n [tend] Update on your delegated work\n-muse says: the vendor list is private\n+muse says: the vendor list is secret\n @muse{mark}1 new update(s) on your assignment.\n\\ No newline at end of file\n"
        );
        let shown = super::device_diff(&edited, false);
        assert_eq!(shown, "diff --git a/log b/log\n[external]\n");
        // A removed wake (only the old side holds it), a hunk holding only
        // the mark's line, and a wake without the mark after an ordinary
        // first line: each section goes.
        let removed = format!(
            "diff --git a/log b/log\n--- a/log\n+++ b/log\n@@ -1,3 +1 @@\n{}\n+ok\n",
            wake.lines()
                .map(|line| format!("-{line}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let tail = format!("diff --git a/log b/log\n@@ -3 +3 @@\n @muse{mark}1 new update(s) on your assignment.\n");
        let asked = "diff --git a/q b/q\n@@ -0,0 +1,2 @@\n+first line\n+[tend] a question from an external participant: which repo?\n";
        for (diff, header) in [
            (removed.as_str(), "a/log"),
            (tail.as_str(), "a/log"),
            (asked, "a/q"),
        ] {
            let shown = super::device_diff(diff, false);
            assert!(
                shown.ends_with("[external]\n") && shown.contains(header),
                "{shown}"
            );
            assert!(
                !shown.contains("muse") && !shown.contains("which repo"),
                "{shown}"
            );
        }
        // An ordinary diff keeps every line but its digests.
        assert_eq!(
            super::device_diff(other, false),
            other.replace("index 1111111..2222222 100644\n", "")
        );
    }

    /// A truncated diff, as an older host cuts it (no lookahead, so a
    /// generated id glued to letters may be cut mid-way, or a wake's last
    /// line cut before its mark): a device never gets its last section.
    #[test]
    fn a_devices_truncated_diff_withholds_its_last_section() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let id = &identity["external:".len()..identity.rfind(':').unwrap()];
        let first = "diff --git a/ok b/ok\n--- a/ok\n+++ b/ok\n@@ -1 +1 @@\n-old\n+new\n";
        let diff = format!(
            "{first}diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -0,0 +1,2 @@\n+kept\n+my{}",
            &id[..20]
        );
        assert_eq!(crate::collaboration::redact::redact_text(&diff), None);
        let shown = super::device_diff(&diff, true);
        assert_eq!(shown, format!("{first}[external]\n"));
        // The bound inside the last section's own header (a path naming
        // an id, cut short): the header goes too.
        let header = format!("{first}diff --git a/my{}", &id[..20]);
        assert_eq!(crate::collaboration::redact::redact_text(&header), None);
        assert_eq!(
            super::device_diff(&header, true),
            format!("{first}[external]\n")
        );
        // A wake whose last line the bound cut inside "@muse (external
        // participant) posted": the header line left reads as no wake.
        let mark = crate::collaboration::EXTERNAL_NOTICE_MARK;
        let wake = format!(
            "[tend] Update on your delegated work\n@muse{mark}posted 1 new update(s): the vendor list is private"
        );
        assert!(crate::collaboration::external_wake_prompt(&wake));
        let lines: Vec<String> = wake.lines().map(|line| format!("+{line}")).collect();
        let whole = format!(
            "diff --git a/log b/log\n--- a/log\n+++ b/log\n@@ -0,0 +1,2 @@\n{}",
            lines.join("\n")
        );
        let cut = &whole[..whole.find(mark).unwrap() + 5];
        assert!(!crate::collaboration::holds_external_wake(cut), "{cut}");
        for diff in [cut.to_owned(), format!("{first}{cut}")] {
            let shown = super::device_diff(&diff, true);
            assert!(shown.ends_with("[external]\n"), "{shown}");
            assert!(
                !shown.contains("muse") && !shown.contains("a/log"),
                "{shown}"
            );
        }
        // Cut at a line's end, the last section still goes; not truncated,
        // every line stays.
        let at_line = format!("{first}diff --git a/g b/g\n+a\n");
        assert_eq!(
            super::device_diff(&at_line, true),
            format!("{first}[external]\n")
        );
        assert_eq!(super::device_diff(&at_line, false), at_line);
        assert_eq!(super::device_diff("+a\n+b", false), "+a\n+b");
    }

    /// A hunk header's suffix, source text git copied from above the hunk
    /// (here a recorded notice), is on neither side: a device keeps only
    /// the header's ranges, the hunk's lines as they are.
    #[test]
    fn a_devices_hunk_header_keeps_only_its_ranges() {
        let mark = crate::collaboration::EXTERNAL_NOTICE_MARK;
        let diff = format!(
            "diff --git a/log b/log\n--- a/log\n+++ b/log\n@@ -10,2 +10,3 @@ @muse{mark}an update: the vendor list is private\n a\n+b\n c\n@@ -40 +41 @@\n-x\n+y\n"
        );
        let shown = super::device_diff(&diff, false);
        assert_eq!(
            shown,
            "diff --git a/log b/log\n--- a/log\n+++ b/log\n@@ -10,2 +10,3 @@\n a\n+b\n c\n@@ -40 +41 @@\n-x\n+y\n"
        );
    }

    /// A binary section (`--binary` data a device could decode, or git's
    /// "Binary files" line) reads as its header and the placeholder, a wake
    /// in it or not; a text section beside it stays.
    #[test]
    fn a_devices_diff_withholds_every_binary_section() {
        let text = "diff --git a/ok b/ok\n--- a/ok\n+++ b/ok\n@@ -1 +1 @@\n-old\n+new\n";
        let patch = "diff --git a/b.bin b/b.bin\nnew file mode 100644\nindex 0000000..1111111\nGIT binary patch\nliteral 12\nTcmZ?d00001\n\nliteral 0\nHcmV?d00001\n\n";
        let named = "diff --git a/c.bin b/c.bin\nindex 2222222..3333333 100644\nBinary files a/c.bin and b/c.bin differ\n";
        let shown = super::device_diff(&format!("{patch}{text}{named}"), false);
        assert_eq!(
            shown,
            format!("diff --git a/b.bin b/b.bin\n[external]\n{text}diff --git a/c.bin b/c.bin\n[external]\n")
        );
    }

    /// A device's evidence: the tree id and the patch digest, which would
    /// confirm hidden content, are a digest of the diff in the response;
    /// evidence with no filed patch keeps none.
    #[test]
    fn a_devices_evidence_ids_are_of_the_diff_it_reads() {
        use sha2::{Digest, Sha256};
        let mut evidence = super::DiffStatus::Available {
            patch_digest: None,
            base_revision: "b".repeat(40),
            revision: "c".repeat(40),
            checkout_name: None,
            summary: super::DiffSummary::default(),
            files: Vec::new(),
            files_omitted: 0,
            private_paths_omitted: 0,
            diff: "diff --git a/f b/f\nindex 1111111..2222222 100644\n+x\n".into(),
            truncated: false,
        };
        super::project_for_device(&mut evidence);
        let shown = "diff --git a/f b/f\n+x\n";
        let mut value = serde_json::to_value(&evidence).unwrap();
        assert_eq!(value["diff"], shown);
        let hash = format!("{:x}", Sha256::digest(shown.as_bytes()));
        for (digest, expected) in [
            (
                serde_json::Value::from("d".repeat(64)),
                serde_json::Value::from(hash.as_str()),
            ),
            (serde_json::Value::Null, serde_json::Value::Null),
        ] {
            value["patch_digest"] = digest;
            super::device_ids(&mut value);
            assert_eq!(value["revision"], hash.as_str());
            assert_eq!(value["patch_digest"], expected);
            assert_eq!(value["base_revision"], "b".repeat(40));
        }
        let mut bare = serde_json::json!({"status": "available", "diff": "x", "revision": "c"});
        super::device_ids(&mut bare);
        assert!(bare.get("patch_digest").is_none(), "{bare}");
    }

    /// The real reader: a patch whose 96 KiB bound falls inside a generated
    /// external id glued to the letters before it. The bound is placed on
    /// what was read past it, so no part of the id is left at the cut.
    #[tokio::test]
    async fn the_read_patch_is_never_cut_inside_an_external_id() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let id = &identity["external:".len()..identity.rfind(':').unwrap()];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        git_fixture(path, &["init", "--template="]);
        std::fs::write(path.join("start"), "start\n").unwrap();
        git_fixture(path, &["add", "--all"]);
        git_fixture(path, &["commit", "-m", "start"]);
        let base = git_fixture(path, &["rev-parse", "HEAD"]);
        let write = |pad: usize| {
            std::fs::write(
                path.join("long"),
                format!("{}my{id} done\n", "x".repeat(pad)),
            )
            .unwrap();
            git_fixture(path, &["add", "--all"]);
            git_fixture(path, &["commit", "--amend", "--allow-empty", "-m", "long"]);
            git_fixture(path, &["rev-parse", "HEAD"])
        };
        git_fixture(path, &["commit", "--allow-empty", "-m", "long"]);
        let first = write(1000);
        let read = git_fixture(
            path,
            &[
                "diff",
                "--patch",
                "--unified=3",
                "--binary",
                "--full-index",
                &base,
                &first,
            ],
        );
        let at = read.find(&format!("my{id}")).unwrap();
        // Twenty bytes of the id before the bound.
        let revision = write(1000 + PATCH_BYTES - at - 22);
        let checkout = WorkCheckout {
            path: path.to_str().unwrap().into(),
            ..WorkCheckout::default()
        };
        let rendered = render(&checkout, path, base, revision, &[], &[])
            .await
            .unwrap();
        let DiffStatus::Available {
            diff, truncated, ..
        } = rendered
        else {
            panic!("{rendered:?}");
        };
        assert!(truncated);
        assert!(diff.len() <= PATCH_BYTES);
        assert!(
            !diff.contains("external_"),
            "{}",
            &diff[diff.len().saturating_sub(40)..]
        );
    }

    /// A review diff's cut never ends inside an external id glued to the
    /// letters before it, which a device would read unredacted.
    #[test]
    fn a_patch_is_never_cut_inside_an_external_id() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let id = &identity["external:".len()..identity.rfind(':').unwrap()];
        let mut diff = format!("{}\n+my{id} done\n", "x".repeat(super::PATCH_BYTES - 25));
        assert!(super::bound_patch(&mut diff));
        assert!(diff.len() <= super::PATCH_BYTES);
        assert!(!diff.contains("external_"), "{}", &diff[diff.len() - 30..]);
        let mut short = "+ok\n".to_owned();
        assert!(!super::bound_patch(&mut short));
    }

    use super::*;
    use crate::dashboard::work_store::WorkStore;
    use crate::review::{ActorKind, NewReview, ReviewActor};
    use crate::work::{WorkEdit, WorkIdentity};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    fn git_fixture(path: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .arg("-C")
            .arg(path)
            .args([
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=Test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one review fixture covers patch limits and private paths
    async fn review_fetch_compares_the_recorded_trees_with_complete_summary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        git_fixture(path, &["init", "--template="]);
        std::fs::write(path.join("old name"), "old content\n").unwrap();
        std::fs::write(path.join("deleted"), "remove\n").unwrap();
        std::fs::write(path.join("a-dirty"), "original\n").unwrap();
        git_fixture(path, &["add", "--all"]);
        git_fixture(path, &["commit", "-m", "start"]);
        let committed = git_fixture(path, &["rev-parse", "HEAD"]);
        std::fs::write(path.join(".env"), "UNTRACKED_SECRET\n").unwrap();
        std::fs::write(path.join("a-dirty"), "TRACKED_SECRET\n").unwrap();
        git_fixture(path, &["add", "--all"]);
        // Model a checkout where .env is unignored, independently of the
        // machine's Git ignore file.
        git_fixture(path, &["add", "--force", "--", ".env"]);
        git_fixture(path, &["commit", "-m", "start snapshot"]);
        let base = git_fixture(path, &["rev-parse", "HEAD"]);
        git_fixture(path, &["reset", "--hard", &committed]);
        std::fs::rename(path.join("old name"), path.join("renamed")).unwrap();
        std::fs::remove_file(path.join("deleted")).unwrap();
        std::fs::write(path.join("binary"), [0, 1, 2]).unwrap();
        std::fs::write(path.join("a-dirty"), "result changes the private path\n").unwrap();
        std::fs::write(path.join("patch"), "result\n".repeat(PATCH_BYTES / 4)).unwrap();
        for number in 0..FILE_LIMIT {
            std::fs::write(path.join(format!("small-{number:04}")), "line\n").unwrap();
        }
        git_fixture(path, &["add", "--all"]);
        git_fixture(path, &["commit", "-m", "result"]);
        let revision = git_fixture(path, &["rev-parse", "HEAD"]);
        std::fs::write(path.join("later"), "unrelated\n").unwrap();
        git_fixture(path, &["add", "--all"]);
        git_fixture(path, &["commit", "-m", "later"]);
        std::fs::write(path.join("patch"), "working tree only\n").unwrap();

        let identity = WorkIdentity::new("test", "WORK-1");
        let mut work_store = WorkStore::memory();
        work_store
            .edit_as(
                identity.clone(),
                WorkEdit {
                    checkout: Some(WorkCheckout {
                        path: path.to_str().unwrap().into(),
                        selected: path.to_str().unwrap().into(),
                        source: Some(path.to_str().unwrap().into()),
                        start_snapshot: Some(base.clone()),
                        base_commit: Some(committed),
                        ..WorkCheckout::default()
                    }),
                    ..WorkEdit::default()
                },
                Some(&crate::work_verify::Declarer::Operator),
            )
            .await
            .unwrap();
        let works = Arc::new(Mutex::new(work_store));
        let reviews = ReviewStore::in_memory();
        let item = reviews
            .create(NewReview {
                target: ReviewTarget::Work {
                    workspace: identity.workspace_id,
                    work: identity.work_id,
                    alias: None,
                    pipeline_generation: None,
                },
                summary: "Review this result".into(),
                anchor: None,
                idempotency_key: None,
                requested_by: ReviewActor {
                    kind: ActorKind::Agent,
                    label: None,
                },
                decision: Some(crate::decision::Decision {
                    evidence: vec![Evidence::Commit {
                        sha: revision.clone(),
                        repo: Some(path.join("unrelated-checkout").display().to_string()),
                    }],
                    ..crate::decision::Decision::default()
                }),
            })
            .await
            .unwrap();

        let result = fetch(&reviews, &works, None, item.id.clone(), None)
            .await
            .unwrap();
        assert_eq!(result.review_id, item.id);
        let DiffStatus::Available {
            base_revision,
            patch_digest: _,
            revision: served,
            checkout_name,
            summary,
            files,
            files_omitted,
            private_paths_omitted,
            diff,
            truncated,
        } = result.evidence
        else {
            panic!("{:?}", result.evidence);
        };
        assert_eq!(base_revision, base);
        assert_eq!(served, revision);
        assert_eq!(
            checkout_name.as_deref(),
            path.file_name().and_then(|name| name.to_str())
        );
        assert_eq!(summary.files, FILE_LIMIT + 4);
        assert_eq!(summary.added, (FILE_LIMIT + PATCH_BYTES / 4) as u64);
        assert_eq!(summary.deleted, 1);
        assert_eq!(summary.binary, 1);
        assert_eq!(files.len(), FILE_LIMIT);
        assert_eq!(files_omitted, 4);
        assert_eq!(private_paths_omitted, 2);
        assert!(!files
            .iter()
            .any(|file| matches!(file.path.as_str(), ".env" | "a-dirty")));
        assert!(!diff.contains(".env"));
        assert!(!diff.contains("a-dirty"));
        assert!(!diff.contains("_SECRET"));
        let rename = files.iter().find(|file| file.status == 'R').unwrap();
        assert_eq!(rename.path, "renamed");
        assert_eq!(rename.old_path.as_deref(), Some("old name"));
        assert!(truncated);
        assert!(diff.len() <= PATCH_BYTES);
        assert!(diff.contains("+result"));
        assert!(!diff.contains("working tree only"));
        assert!(!diff.contains("later"));
    }

    #[tokio::test]
    async fn review_evidence_refuses_off_task_and_rebased_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        git_fixture(path, &["init", "--template="]);
        git_fixture(path, &["commit", "--allow-empty", "-m", "root"]);
        let root = git_fixture(path, &["rev-parse", "HEAD"]);
        std::fs::write(path.join("before"), "at task start\n").unwrap();
        git_fixture(path, &["add", "before"]);
        git_fixture(path, &["commit", "-m", "task start"]);
        let base = git_fixture(path, &["rev-parse", "HEAD"]);
        std::fs::write(path.join("result"), "task result\n").unwrap();
        git_fixture(path, &["add", "result"]);
        git_fixture(path, &["commit", "-m", "task result"]);
        let tree = git_fixture(path, &["rev-parse", "HEAD^{tree}"]);
        let unrelated = git_fixture(path, &["commit-tree", &tree, "-m", "unrelated"]);
        git_fixture(path, &["rebase", "--onto", &root, &base]);
        let rebased = git_fixture(path, &["rev-parse", "HEAD"]);

        let path = path.to_str().unwrap();
        let checkout = WorkCheckout {
            path: path.into(),
            selected: path.into(),
            source: Some(path.into()),
            base_commit: Some(base.clone()),
            ..WorkCheckout::default()
        };
        for revision in [unrelated, rebased] {
            assert!(matches!(
                compare(&checkout, base.clone(), revision).await,
                Err(Reason::NotFromTask)
            ));
        }
    }
}
