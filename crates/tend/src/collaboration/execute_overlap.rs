//! Two agents must not be told to edit the same files at once.
//!
//! An execute request's `paths` used to be advisory: nothing stopped a
//! second agent from being told to edit the same files while the first was
//! still at it. The store now reserves the files an execute request claims
//! and refuses a new one, or a move of one to another agent, that overlaps
//! a reservation held by another agent, unless the sender says the overlap
//! is intended (`allow_path_overlap`). Requests queued for the same agent
//! are not compared: it takes them in turn.
//!
//! Deterministic and local, and no git is run:
//! - each path resolves against the recipient's working directory the way
//!   the filesystem resolves it (each existing component's symlink followed
//!   before a later `..`; the part that does not exist yet as written), so
//!   `../shared` from two sibling directories, or a symlink and its target,
//!   are one path;
//! - a glob counts from its literal prefix (`src/**/*.rs` holds `src`);
//! - no paths means the whole checkout: the nearest directory holding a
//!   `.git` entry, else the working directory itself — except that a
//!   directory outside any checkout that holds the home directory (home
//!   itself, or one above it) reserves nothing: it is not a checkout, and
//!   claiming it would block every agent under home. Named paths from
//!   there still reserve.
//!
//! The resolved paths are stored on the request (`execute_scope`) when it is
//! accepted, so the reservation does not drift when its recipient session is
//! later pinned or rebound. A reservation lasts while the request is open,
//! which is why an execute request must expect a reply: a no-reply request
//! completes when it is claimed, before any edit is made. An execute request
//! whose recipient has no known working directory cannot be checked and is
//! refused the same way.
//!
//! One exception, judged by the daemon before it reserves
//! ([`super::CollaborationStore::create_past_rested`]): a pathless follow-up
//! from the person does not wait on another such follow-up whose session is
//! at rest. The stored reservation stays and holds again for everyone once
//! that session works.

use super::{CollaborationError, CollaborationRequest, NewRequest, Participant, WorkMode};
use std::path::{Component, Path, PathBuf};

/// The reservation `input` would take for `to`, or why it is refused.
/// `None` when no reservation applies (read-only, console, opted out).
pub(super) fn reserve<'a>(
    open: impl IntoIterator<Item = &'a CollaborationRequest>,
    to: &Participant,
    input: &NewRequest,
) -> Result<Option<Vec<String>>, CollaborationError> {
    if input.work_mode != WorkMode::Execute || input.allow_path_overlap || to.console {
        return Ok(None);
    }
    // An external endpoint has no local checkout, so it reserves no path — even
    // an Execute request. Its result is recorded by the authenticated submit
    // handler, never by a local `tend_file_result` against a reserved path.
    if to.is_external() {
        return Ok(None);
    }
    if !input.expects_reply {
        return Err(refused(
            "an execute request needs a reply: its reservation lasts until the reply, and a no-reply request ends when it is claimed",
        ));
    }
    let home = home();
    let scope = scope_for(to, &input.paths, home.as_deref())?;
    check(
        open.into_iter()
            .filter(|held| !input.rested_holds.contains(&held.id)),
        &to.agent_session_id,
        &scope,
        None,
        home.as_deref(),
    )?;
    Ok(Some(scope))
}

/// Re-check a held request about to move to `to`, excluding itself, and
/// return its new reservation.
pub(super) fn rebind<'a>(
    open: impl IntoIterator<Item = &'a CollaborationRequest>,
    request: &CollaborationRequest,
    to: &Participant,
) -> Result<Option<Vec<String>>, CollaborationError> {
    if request.work_mode != WorkMode::Execute || request.allow_path_overlap || to.console {
        return Ok(None);
    }
    let home = home();
    let scope = scope_for(to, &request.paths, home.as_deref())?;
    check(
        open,
        &to.agent_session_id,
        &scope,
        Some(&request.id),
        home.as_deref(),
    )?;
    Ok(Some(scope))
}

/// A concrete session about to adopt a request addressed to its pane's
/// pending placeholder: the reservation must hold in the directory that
/// session really works in. `Ok(Some(scope))` is the reservation to store,
/// `Ok(None)` leaves it unchanged, and an error means the adopting session
/// may not take it (it stays queued).
pub(super) fn adopt<'a>(
    open: impl IntoIterator<Item = &'a CollaborationRequest>,
    request: &CollaborationRequest,
    caller: &Participant,
) -> Result<Option<Vec<String>>, CollaborationError> {
    if request.work_mode != WorkMode::Execute || request.allow_path_overlap || caller.console {
        return Ok(None);
    }
    let home = home();
    let scope = scope_for(caller, &request.paths, home.as_deref())?;
    if request.execute_scope.as_ref() == Some(&scope) {
        return Ok(None);
    }
    check(
        open,
        &caller.agent_session_id,
        &scope,
        Some(&request.id),
        home.as_deref(),
    )?;
    Ok(Some(scope))
}

fn refused(reason: &str) -> CollaborationError {
    CollaborationError::ExecuteUnreserved(reason.to_owned())
}

fn scope_for(
    to: &Participant,
    paths: &[String],
    home: Option<&Path>,
) -> Result<Vec<String>, CollaborationError> {
    let Some(cwd) = to.cwd.as_deref().filter(|cwd| Path::new(cwd).is_absolute()) else {
        return Err(refused(
            "the recipient has no known working directory, so its paths cannot be reserved; retry once it has registered, or set allow_path_overlap",
        ));
    };
    Ok(scope_with_home(Path::new(cwd), paths, home)
        .into_iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect())
}

fn check<'a>(
    open: impl IntoIterator<Item = &'a CollaborationRequest>,
    recipient: &str,
    wanted: &[String],
    except: Option<&str>,
    home: Option<&Path>,
) -> Result<(), CollaborationError> {
    if wanted.is_empty() {
        return Ok(());
    }
    for request in open {
        if request.work_mode != WorkMode::Execute
            || request.status.is_terminal()
            || request.allow_path_overlap
            || request.to.agent_session_id == recipient
            || Some(request.id.as_str()) == except
        {
            continue;
        }
        let held = held_with_home(request, home);
        for mine in wanted {
            if let Some(other) = held.iter().find(|other| overlaps(mine, other)) {
                return Err(CollaborationError::PathOverlap {
                    request_id: request.id.clone(),
                    path: if mine.len() <= other.len() {
                        mine
                    } else {
                        other
                    }
                    .clone(),
                });
            }
        }
    }
    Ok(())
}

/// What an open request holds now, as the overlap check reads it: its
/// stored scope (or one derived for a request accepted before scopes were
/// stored), less a home-wide claim of a request naming no path. Empty when
/// it reserves nothing.
fn held_with_home(request: &CollaborationRequest, home: Option<&Path>) -> Vec<String> {
    let mut held = match &request.execute_scope {
        Some(scope) => scope.clone(),
        // Accepted before reservations existed: derive it the same way
        // when its recipient's directory is known.
        None => scope_for(&request.to, &request.paths, home).unwrap_or_default(),
    };
    // Stored before a pathless request in or above home stopped
    // reserving: it holds nothing now either.
    if names_no_path(&request.paths) {
        held.retain(|path| !home_wide(Path::new(path), home));
    }
    held
}

/// [`held_with_home`] against this host's home directory.
pub(super) fn held(request: &CollaborationRequest) -> Vec<String> {
    held_with_home(request, home().as_deref())
}

/// Absolute paths a request claims. No paths means the whole checkout,
/// or nothing from a directory in or above home outside any checkout.
#[cfg(test)]
fn scope(cwd: &Path, paths: &[String]) -> Vec<PathBuf> {
    scope_with_home(cwd, paths, None)
}

fn scope_with_home(cwd: &Path, paths: &[String], home: Option<&Path>) -> Vec<PathBuf> {
    let base = resolve(cwd);
    let claimed: Vec<PathBuf> = paths
        .iter()
        .map(|path| literal_prefix(path.trim()))
        .filter(|path| !path.is_empty())
        .map(|path| resolve(&base.join(path)))
        .collect();
    if !claimed.is_empty() {
        return claimed;
    }
    let root = checkout_root(&base).unwrap_or(base);
    // Only a request naming no path at all; an explicit path with no
    // literal prefix (`/*`) keeps claiming the whole directory.
    if names_no_path(paths) && home_wide(&root, home) {
        Vec::new()
    } else {
        vec![root]
    }
}

fn names_no_path(paths: &[String]) -> bool {
    paths.iter().all(|path| path.trim().is_empty())
}

/// The home directory, resolved the way claims are.
fn home() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(home) = TEST_HOME.with(|home| home.borrow().clone()) {
        return Some(home);
    }
    dirs::home_dir()
        .filter(|home| home.is_absolute())
        .map(|home| resolve(&home))
}

#[cfg(test)]
thread_local! {
    static TEST_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Stand in for the home directory on this test thread until the guard
/// drops.
#[cfg(all(test, unix))] // its callers are unix-only
pub(super) fn set_test_home(home: PathBuf) -> impl Drop {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_HOME.with(|slot| *slot.borrow_mut() = None);
        }
    }
    TEST_HOME.with(|slot| *slot.borrow_mut() = Some(home));
    Reset
}

/// `dir` holds all of home (home itself or a directory above it) and is
/// not inside a checkout: too wide for a claim nobody named.
fn home_wide(dir: &Path, home: Option<&Path>) -> bool {
    home.is_some_and(|home| home.starts_with(dir)) && checkout_root(dir).is_none()
}

/// Resolve `path` the way the filesystem would: each existing component is
/// resolved (symlinks followed) before the next one, so `link/..` is the
/// parent of the link's target, not of the link. From the first component
/// that does not exist, the rest is applied as written.
fn resolve(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut exists = true;
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
                // `missing/..` can lead back into a real directory.
                if !exists {
                    if let Ok(real) = crate::paths::canonicalize(&out) {
                        out = real;
                        exists = true;
                    }
                }
            }
            other => {
                out.push(other.as_os_str());
                if exists {
                    match crate::paths::canonicalize(&out) {
                        Ok(real) => out = real,
                        Err(_) => exists = false,
                    }
                }
            }
        }
    }
    out
}

/// The nearest directory at or above `dir` with a `.git` entry (a
/// directory, or the file a linked worktree has).
fn checkout_root(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|ancestor| std::fs::symlink_metadata(ancestor.join(".git")).is_ok())
        .map(Path::to_path_buf)
}

/// The part of a path before its first glob character, cut back to a
/// whole component (`src/**/x.rs` → `src`, `src/a*.rs` → `src`).
fn literal_prefix(path: &str) -> &str {
    let Some(glob) = path.find(['*', '?', '[', '{']) else {
        return path;
    };
    match path[..glob].rfind('/') {
        Some(slash) => &path[..slash],
        // A glob in the first component: the whole directory it sits in.
        None => ".",
    }
}

/// `inner` is `outer` or inside it, by whole components. On macOS and
/// Windows, whose default volumes ignore case, components compare without
/// case: the part of a claim that does not exist yet keeps the spelling it
/// was given, and `../wt-api` and `../wt-API` name one future directory
/// there. Folding can only find more overlaps, never fewer. It is plain
/// lowercasing, not the volume's own folding or Unicode normalization:
/// names that alias only through those (`ſ` for `s`, a decomposed accent)
/// are not caught, so one worktree must be spelled one way.
fn within(inner: &str, outer: &str) -> bool {
    #[cfg(any(target_os = "macos", windows))]
    {
        let (inner, outer) = (inner.to_lowercase(), outer.to_lowercase());
        Path::new(&inner).starts_with(Path::new(&outer))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Path::new(inner).starts_with(Path::new(outer))
    }
}

/// One path is the other or inside it, by whole components.
fn nested(a: &str, b: &str) -> bool {
    within(a, b) || within(b, a)
}

/// Two claims touch the same files: one is the other or inside it, unless
/// the inner one sits in a separate checkout below the outer one (a linked
/// worktree kept inside the repository, such as `.claude/worktrees/…`).
fn overlaps(a: &str, b: &str) -> bool {
    if !nested(a, b) {
        return false;
    }
    let (outer, inner) = if within(b, a) { (a, b) } else { (b, a) };
    let existing = Path::new(inner)
        .ancestors()
        .find(|ancestor| ancestor.exists())
        .unwrap_or(Path::new(inner));
    // Only positive evidence of a distinct checkout (its own `.git`
    // strictly inside the outer claim) separates them.
    !checkout_root(existing).is_some_and(|root| {
        let root = root.to_string_lossy();
        within(&root, outer) && !within(outer, &root)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkout_scope(cwd: &Path, paths: &[&str]) -> Vec<PathBuf> {
        scope(
            cwd,
            &paths.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>(),
        )
    }

    #[test]
    fn paths_resolve_against_the_directory_and_globs_count_from_their_prefix() {
        use crate::test_paths::abs_path;
        let cwd = abs_path("/nonexistent-tend-test/tend");
        let cwd = cwd.as_path();
        assert_eq!(
            checkout_scope(
                cwd,
                &["./crates/tend/../tend-cli/src/", "docs/**/*.md", "*.toml"]
            ),
            [
                abs_path("/nonexistent-tend-test/tend/crates/tend-cli/src"),
                abs_path("/nonexistent-tend-test/tend/docs"),
                abs_path("/nonexistent-tend-test/tend"),
            ]
        );
        assert!(overlaps("/a/b", "/a/b/c"));
        assert!(!overlaps("/a/b", "/a/bc"));
    }

    /// Two spellings of one future worktree on a volume that ignores case
    /// are one claim; a case-sensitive host keeps them apart, as its
    /// filesystem does.
    #[test]
    fn claims_differing_only_in_case_follow_the_platform_volume() {
        let folded = cfg!(any(target_os = "macos", windows));
        assert_eq!(overlaps("/w/repo-wt-api", "/w/repo-wt-API"), folded);
        assert_eq!(overlaps("/w/Repo-wt-api/src", "/w/repo-WT-api"), folded);
        assert!(!overlaps("/w/repo-wt-api", "/w/repo-wt-apix"));
    }

    #[test]
    fn real_directories_without_git_still_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::canonicalize(dir.path()).unwrap();
        // No `.git` anywhere: nesting alone decides.
        std::fs::create_dir_all(root.join("nongit/src/a")).unwrap();
        let outer = root.join("nongit/src").to_string_lossy().into_owned();
        assert!(overlaps(
            &outer,
            &root.join("nongit/src/a").to_string_lossy()
        ));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_names_resolve_to_the_files_they_reach() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("repo/.git")).unwrap();
        std::fs::create_dir_all(root.join("repo/real/a")).unwrap();
        std::fs::create_dir_all(root.join("other/sub")).unwrap();
        std::os::unix::fs::symlink(root.join("repo/real"), root.join("repo/alias")).unwrap();
        std::os::unix::fs::symlink(root.join("other/sub"), root.join("repo/link")).unwrap();
        let repo = root.join("repo");
        assert_eq!(
            checkout_scope(&repo, &["alias/a/new.rs"]),
            [root.join("repo/real/a/new.rs")]
        );
        assert_eq!(
            checkout_scope(&repo, &["real/a"]),
            [root.join("repo/real/a")]
        );
        // `link/..` is the parent of the link's target, as the filesystem
        // resolves it, not `repo` itself.
        assert_eq!(
            checkout_scope(&repo, &["link/../shared"]),
            [root.join("other/shared")]
        );
        assert_eq!(
            checkout_scope(&repo, &["missing/../real/a"]),
            [root.join("repo/real/a")]
        );
    }

    #[test]
    fn only_a_pathless_claim_in_or_above_home_outside_a_checkout_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::canonicalize(dir.path()).unwrap();
        let home = root.join("plain/home");
        std::fs::create_dir_all(&home).unwrap();
        let none: &[String] = &[];
        let glob = ["/*".to_owned()];
        // Home and a directory above it, outside any checkout.
        assert!(scope_with_home(&home, none, Some(&home)).is_empty());
        assert!(scope_with_home(&root.join("plain"), none, Some(&home)).is_empty());
        // An explicit path with no literal prefix still claims.
        assert_eq!(
            scope_with_home(&home, &glob, Some(&home)),
            std::slice::from_ref(&home)
        );
        // Home that is a checkout, or sits inside one, keeps its claim.
        let repo_home = root.join("repo/home");
        std::fs::create_dir_all(root.join("repo/.git")).unwrap();
        std::fs::create_dir_all(&repo_home).unwrap();
        assert_eq!(
            scope_with_home(&repo_home, none, Some(&repo_home)),
            [root.join("repo")]
        );
        let git_home = root.join("git-home");
        std::fs::create_dir_all(git_home.join(".git")).unwrap();
        assert_eq!(
            scope_with_home(&git_home, none, Some(&git_home)),
            std::slice::from_ref(&git_home)
        );
        // A sibling of home is not above it.
        assert_eq!(
            scope_with_home(&root.join("plain/other"), none, Some(&home)),
            [root.join("plain/other")]
        );
    }

    #[test]
    fn no_paths_claims_the_checkout_root_found_by_its_git_entry() {
        let dir = tempfile::tempdir().unwrap();
        let repo = crate::paths::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("crates/a")).unwrap();
        assert_eq!(
            checkout_scope(&repo.join("crates/a"), &[]),
            std::slice::from_ref(&repo)
        );
        // A linked worktree marks itself with a `.git` file.
        let linked = repo.join("wt");
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::write(linked.join(".git"), "gitdir: elsewhere").unwrap();
        assert_eq!(checkout_scope(&linked, &[]), std::slice::from_ref(&linked));
        // The repository's whole-checkout claim does not reach into it.
        let outer = repo.to_string_lossy().into_owned();
        assert!(!overlaps(&outer, &linked.join("src").to_string_lossy()));
        assert!(overlaps(&outer, &repo.join("crates/a").to_string_lossy()));
    }
}
