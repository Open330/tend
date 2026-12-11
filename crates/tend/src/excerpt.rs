//! Reading a file excerpt confined to a checkout, symlink-proof.
//!
//! An excerpt names a path relative to a Work's checkout. The read must never
//! escape that checkout nor read Git metadata, and must be free of the
//! time-of-check/time-of-use race a "canonicalize then open by name" approach
//! leaves open (a component swapped for a symlink between the check and the
//! open). This module is the single confined reader both the dashboard relay
//! (the local agent's `tend_call_peer @name` path) and the owner CLI
//! (`tend external assign --input excerpt=…`) use, so neither follows a symlink
//! out of the checkout.

use std::path::Path;

/// The largest excerpt text that may be sent out, after line-cutting.
pub const MAX_EXCERPT_BYTES: usize = 8 * 1024;
/// A file larger than this is refused before reading (a cut still needs the
/// whole file in memory).
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// True when `component` names `.git` by any spelling a filesystem might fold to
/// it: case (`.GIT`, `.Git`), or trailing dots/spaces (`.git.`, `.git `, which a
/// Windows-style open strips). `.git` is pure ASCII, so its NFC and NFD normal
/// forms are byte-identical to the input — a decomposed look-alike cannot
/// *become* `.git` without already being these bytes — so an ASCII case-fold
/// after trimming the trailing punctuation is normalization-safe without a
/// Unicode table.
pub fn is_git_component(component: &str) -> bool {
    component
        .trim_end_matches(['.', ' '])
        .eq_ignore_ascii_case(".git")
}

/// Reject a checkout-relative path with any `..`, any absolute root, or any
/// `.git` component, splitting on both `/` and `\` so a backslash path cannot
/// hide a component.
pub fn reject_unsafe_path(path: &str) -> Result<(), String> {
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(
            "an excerpt path is relative to the Work's checkout, without .. or .git".into(),
        );
    }
    for part in path.split(['/', '\\']) {
        // `..` is matched on the raw component (trimming trailing dots would
        // erase it); `.git` is matched normalization-safe by is_git_component.
        if part == ".." || is_git_component(part) {
            return Err(
                "an excerpt path is relative to the Work's checkout, without .. or .git".into(),
            );
        }
    }
    Ok(())
}

/// Parse `START-END` (1-based, inclusive) or a single `N`.
pub fn parse_lines(lines: &str) -> Result<(usize, usize), String> {
    let (start, end) = lines.split_once('-').unwrap_or((lines, lines));
    match (start.trim().parse::<usize>(), end.trim().parse::<usize>()) {
        (Ok(start), Ok(end)) if start >= 1 && end >= start => Ok((start, end)),
        _ => Err("excerpt lines are START-END, 1-based".into()),
    }
}

/// Read `path`, relative to `checkout` and confined to it, and cut `lines`
/// (`None` = the whole file). Symlink-proof and race-free (see module docs).
pub fn read(checkout: &Path, path: &str, lines: Option<&str>) -> Result<String, String> {
    reject_unsafe_path(path)?;
    let content = read_confined(checkout, path)?;
    let text = match lines {
        Some(lines) => {
            let (start, end) = parse_lines(lines)?;
            content
                .lines()
                .skip(start - 1)
                .take(end - start + 1)
                .collect::<Vec<_>>()
                .join("\n")
        }
        None => content,
    };
    if text.len() > MAX_EXCERPT_BYTES {
        return Err(format!(
            "excerpt {path}: longer than {MAX_EXCERPT_BYTES} bytes; cut a smaller range"
        ));
    }
    Ok(text)
}

/// Open `path` under `root` one component at a time with `O_NOFOLLOW`, so no
/// symlink on the path (nor a swapped-in one) is ever traversed, and read the
/// final file through its own descriptor — what is read is exactly what was
/// checked. [`reject_unsafe_path`] has already refused `..`, absolute roots and
/// `.git`; this refuses them again defensively and refuses any symlink.
///
/// Uses `rustix`'s safe, owned-fd `openat` (the crate forbids `unsafe`), with
/// `O_NOFOLLOW` so a symlink component fails with `ELOOP` and is never followed.
#[cfg(unix)]
fn read_confined(root: &Path, path: &str) -> Result<String, String> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::io::Read as _;
    use std::os::fd::OwnedFd;

    let dir_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC;
    // The checkout itself is opened O_NOFOLLOW|O_DIRECTORY: even its final leg
    // is not followed if it is a symlink.
    let mut dir: OwnedFd = open(root, dir_flags, Mode::empty())
        .map_err(|_| "the Work's checkout is unreadable".to_owned())?;
    let components: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
    let Some((last, parents)) = components.split_last() else {
        return Err(format!("excerpt {path}: not a file"));
    };
    for component in parents {
        if *component == ".." || is_git_component(component) {
            return Err(format!("excerpt {path}: not inside the checkout"));
        }
        // openat(dirfd, component, O_NOFOLLOW|O_DIRECTORY): a symlink component
        // fails with ELOOP and is never traversed.
        dir = openat(&dir, *component, dir_flags, Mode::empty())
            .map_err(|_| format!("excerpt {path}: no such directory inside the checkout"))?;
    }
    if *last == ".." || is_git_component(last) {
        return Err(format!("excerpt {path}: not inside the checkout"));
    }
    // Open the final component O_NONBLOCK|O_NOFOLLOW: a symlink still fails with
    // ELOOP, and O_NONBLOCK keeps a FIFO (or a device) from blocking the open
    // before we can check the file type. We fstat the opened fd and require a
    // regular file before reading, so a FIFO swapped in cannot hang a worker.
    let file_fd: OwnedFd = openat(
        &dir,
        *last,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| format!("excerpt {path}: no such file inside the checkout"))?;
    let meta = rustix::fs::fstat(&file_fd).map_err(|e| e.to_string())?;
    if rustix::fs::FileType::from_raw_mode(meta.st_mode) != rustix::fs::FileType::RegularFile {
        return Err(format!(
            "excerpt {path}: not a regular file inside the checkout"
        ));
    }
    if u64::try_from(meta.st_size).unwrap_or(u64::MAX) > MAX_FILE_BYTES {
        return Err(format!("excerpt {path}: the file is too large to cut"));
    }
    // A regular file: O_NONBLOCK has no effect on a regular-file read, so read
    // it normally through its own descriptor.
    let mut file: std::fs::File = file_fd.into();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|_| format!("excerpt {path}: unreadable"))?;
    String::from_utf8(bytes).map_err(|_| format!("excerpt {path}: not UTF-8 text"))
}

/// Non-Unix fallback: canonicalize and confine. (tendd runs on Unix; this keeps
/// the crate building elsewhere.)
#[cfg(not(unix))]
fn read_confined(root: &Path, path: &str) -> Result<String, String> {
    let root = root
        .canonicalize()
        .map_err(|_| "the Work's checkout is unreadable".to_owned())?;
    let file = root
        .join(path)
        .canonicalize()
        .map_err(|_| format!("excerpt {path}: no such file"))?;
    if !file.starts_with(&root) || !file.is_file() {
        return Err(format!("excerpt {path}: not a file inside the checkout"));
    }
    if let Ok(rel) = file.strip_prefix(&root) {
        for part in rel.components() {
            if let std::path::Component::Normal(name) = part {
                if is_git_component(&name.to_string_lossy()) {
                    return Err(format!("excerpt {path}: resolves into a .git directory"));
                }
            }
        }
    }
    let meta = std::fs::metadata(&file).map_err(|e| e.to_string())?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!("excerpt {path}: the file is too large to cut"));
    }
    std::fs::read_to_string(&file).map_err(|_| format!("excerpt {path}: not UTF-8 text"))
}
