//! Transplant a tree delta without consulting repository merge drivers.
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use similar::{capture_diff_slices_deadline, Algorithm, DiffTag};

use super::{bytes, line, Env, Reason};

pub(super) async fn transplant(
    root: &Path,
    scratch: &Path,
    env: Env<'_>,
    from: &str,
    onto: &str,
    changed: &str,
) -> Result<String, Reason> {
    let index = scratch.join("merge-index");
    let mut env = env.to_vec();
    env.push(("GIT_INDEX_FILE", index.as_os_str()));
    let env = env.as_slice();

    // Starting from an empty index makes this independent of previous merges
    // and of the real index, including when the checkout is a linked worktree.
    match tokio::fs::remove_file(&index).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(Reason::SnapshotFailed),
    }
    bytes(
        root,
        &["read-tree", "-i", "-m", "--aggressive", from, onto, changed],
        env,
    )
    .await?;
    let unmerged = bytes(root, &["ls-files", "--unmerged", "-z"], env).await?;
    let unmerged = std::str::from_utf8(&unmerged).map_err(|_| Reason::DirtyPathsChanged)?;
    let mut entries = unmerged.split_terminator('\0');
    while let Some(ancestor) = entries.next() {
        let (old_mode, old_oid, path) = entry(ancestor, "1")?;
        let (left_mode, left_oid, left_path) = entry(entries.next().unwrap_or_default(), "2")?;
        let (right_mode, right_oid, right_path) = entry(entries.next().unwrap_or_default(), "3")?;
        if path != left_path || path != right_path {
            return Err(Reason::DirtyPathsChanged);
        }
        let mode = if old_mode == left_mode {
            right_mode
        } else {
            left_mode
        };
        let old = bytes(root, &["cat-file", "blob", old_oid], env).await?;
        let left = bytes(root, &["cat-file", "blob", left_oid], env).await?;
        let right = bytes(root, &["cat-file", "blob", right_oid], env).await?;
        let merge = merge_lines(&old, &left, &right)?;
        let file = scratch.join("merged-content");
        tokio::fs::write(&file, merge)
            .await
            .map_err(|_| Reason::SnapshotFailed)?;
        let blob = line(
            root,
            &[
                "hash-object",
                "-w",
                "--no-filters",
                file.to_str().ok_or(Reason::SnapshotFailed)?,
            ],
            env,
        )
        .await?;
        bytes(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("{mode},{blob},{path}"),
            ],
            env,
        )
        .await?;
    }
    line(root, &["write-tree"], env).await
}

fn entry<'a>(record: &'a str, stage: &str) -> Result<(&'a str, &'a str, &'a str), Reason> {
    let (meta, path) = record.split_once('\t').ok_or(Reason::DirtyPathsChanged)?;
    let mut fields = meta.split(' ');
    match (fields.next(), fields.next(), fields.next()) {
        (Some(mode @ ("100644" | "100755")), Some(oid), Some(found)) if found == stage => {
            Ok((mode, oid, path))
        }
        _ => Err(Reason::DirtyPathsChanged),
    }
}

struct Edit<'a> {
    old: Range<usize>,
    replacement: &'a [&'a [u8]],
}

fn edits<'a>(old: &[&[u8]], new: &'a [&'a [u8]], deadline: Instant) -> Vec<Edit<'a>> {
    capture_diff_slices_deadline(Algorithm::Myers, old, new, Some(deadline))
        .into_iter()
        .filter_map(|op| {
            let (tag, old, new_range) = op.as_tag_tuple();
            (tag != DiffTag::Equal).then(|| Edit {
                old,
                replacement: &new[new_range],
            })
        })
        .collect()
}

fn merge_lines(old: &[u8], left: &[u8], right: &[u8]) -> Result<Vec<u8>, Reason> {
    fn lines(blob: &[u8]) -> Vec<&[u8]> {
        blob.split_inclusive(|b| *b == b'\n').collect()
    }
    if [old, left, right].iter().any(|blob| blob.contains(&0)) {
        return Err(Reason::DirtyPathsChanged);
    }
    let (old, left, right) = (lines(old), lines(left), lines(right));
    let deadline = Instant::now() + Duration::from_millis(100);
    let mut merged = edits(&old, &left, deadline);
    merged.extend(edits(&old, &right, deadline));
    if Instant::now() >= deadline {
        return Err(Reason::SnapshotFailed);
    }
    merged.sort_by_key(|edit| (edit.old.start, edit.old.end));
    let mut next = 0;
    let mut insert_at = None;
    let mut output = Vec::new();
    for edit in merged {
        let start = edit.old.start;
        if start < next || insert_at == Some(start) {
            return Err(Reason::DirtyPathsChanged);
        }
        output.extend(old[next..start].iter().copied().flatten());
        output.extend(edit.replacement.iter().copied().flatten());
        insert_at = edit.old.is_empty().then_some(start);
        next = edit.old.end;
    }
    output.extend(old[next..].iter().copied().flatten());
    Ok(output)
}
