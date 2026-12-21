//! Adding and removing the Fleet hubs this host trusts
//! (`docs/design/paired-device-provenance.md`), shared by the dashboard
//! route (an authenticated operator) and the local `trusted_hub_*` IPC
//! requests (`tend fleet trust-hub`), which work without a dashboard.
//!
//! The IPC path is authorized by a one-time **enrolment code**: a random
//! code tendd keeps in an owner-only file beside `trusted-hubs.json`. No
//! Tend surface returns it; the person reads the file themselves and types
//! it. It is replaced after every successful change and after
//! [`MAX_WRONG`] wrong attempts, so a code once shown in a terminal is dead
//! once it was used. Checking the code, replacing it and writing the trust
//! file happen under one lock, and the code is replaced before the trust
//! file is written (a failure to replace it changes nothing).
use crate::fleet::NodeId;
use crate::owner_attestation::{self as oa, TrustPaths, TrustedHub, TrustedHubs};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq as _;

/// The enrolment code's file, beside `trusted-hubs.json`.
pub const CODE_FILENAME: &str = "trust-hub-code";

/// Wrong codes before the code is replaced.
pub const MAX_WRONG: u32 = 3;

/// Crockford base32, no I, L, O or U.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Held (`flock`) while the code is checked and replaced and the trust
/// file is written.
const LOCK_FILENAME: &str = "trust-hub.lock";

/// The audit file tendd gives the dashboard, beside the trust file.
const AUDIT_FILENAME: &str = "dashboard-decisions.jsonl";

/// Wrong codes since the last replacement, per code file (one in tendd;
/// tests run several side by side).
struct Gate {
    wrong: Vec<(PathBuf, u32)>,
}

impl Gate {
    fn wrong(&mut self, path: &Path) -> &mut u32 {
        if let Some(index) = self.wrong.iter().position(|(p, _)| p == path) {
            return &mut self.wrong[index].1;
        }
        self.wrong.push((path.to_path_buf(), 0));
        &mut self.wrong.last_mut().expect("just pushed").1
    }
}

/// One writer at a time for the trust file and the code, across the
/// dashboard route and IPC in this process; [`file_lock`] does the same
/// across processes (two daemons on one data directory).
static GATE: tokio::sync::Mutex<Gate> = tokio::sync::Mutex::const_new(Gate { wrong: Vec::new() });

#[must_use]
pub fn code_path(paths: &TrustPaths) -> PathBuf {
    paths.trusted_hubs.with_file_name(CODE_FILENAME)
}

#[must_use]
pub fn audit_path(paths: &TrustPaths) -> PathBuf {
    paths.trusted_hubs.with_file_name(AUDIT_FILENAME)
}

/// What authorizes a change.
pub enum Authority<'a> {
    /// The dashboard authenticated an operator (token or sign-in session).
    Operator,
    /// The enrolment code the person typed (local IPC).
    Code(&'a str),
}

impl Authority<'_> {
    fn source(&self) -> &'static str {
        match self {
            Self::Operator => "dashboard",
            Self::Code(_) => "cli",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustErrorKind {
    Invalid,
    Conflict,
    NotFound,
    Unauthorized,
    Unavailable,
}

#[derive(Debug, Clone)]
pub struct TrustError {
    pub kind: TrustErrorKind,
    pub message: String,
}

impl std::fmt::Display for TrustError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn error(kind: TrustErrorKind, message: impl Into<String>) -> TrustError {
    TrustError {
        kind,
        message: message.into(),
    }
}

/// One hub to trust.
pub use crate::owner_attestation::TrustedHubRequest as AddHub;

/// A committed change: the list now, and its audit line.
#[derive(Debug)]
pub struct Change {
    pub hubs: TrustedHubs,
    pub audit: Value,
}

/// The listing every surface shows: public data only.
#[must_use]
pub fn view(hubs: &TrustedHubs) -> Value {
    json!(hubs
        .hubs
        .iter()
        .map(|hub| json!({
            "node_id": hub.node_id,
            "label": hub.label,
            "fingerprint": oa::fingerprint(&hub.public_key),
            "added_at": hub.added_at,
        }))
        .collect::<Vec<_>>())
}

fn load(paths: &TrustPaths) -> Result<TrustedHubs, TrustError> {
    TrustedHubs::load(&paths.trusted_hubs).map_err(|e| {
        error(
            TrustErrorKind::Unavailable,
            format!("the trusted hubs file is unreadable: {e}"),
        )
    })
}

fn generate() -> String {
    let random = uuid::Uuid::new_v4().into_bytes();
    // 40 bits from the random part of a v4 UUID (bytes 0-5 are random).
    let mut bits = random[..5]
        .iter()
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
    let mut out = [0u8; 8];
    for slot in out.iter_mut().rev() {
        *slot = ALPHABET[usize::try_from(bits & 31).unwrap_or(0)];
        bits >>= 5;
    }
    let text = String::from_utf8_lossy(&out).into_owned();
    format!("{}-{}", &text[..4], &text[4..])
}

/// Upper case, no separators, Crockford's look-alikes folded.
fn normalize(code: &str) -> Vec<u8> {
    code.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        })
        .map(|c| u8::try_from(c).unwrap_or(0))
        .collect()
}

fn write_code(path: &Path) -> std::io::Result<()> {
    let mut text = generate();
    text.push('\n');
    match oa::write_private(path, text.as_bytes()) {
        Ok(()) => Ok(()),
        // The directory may refuse a new file while the code file itself
        // can still be rewritten: replacing it in place is what matters (a
        // torn write leaves no valid code, which refuses).
        Err(error) => {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(path)
                .map_err(|_| error)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()
        }
    }
}

/// Make sure an enrolment code exists (tendd calls this at start).
pub fn ensure_code(paths: &TrustPaths) -> std::io::Result<()> {
    let _lock = file_lock(paths)?;
    let path = code_path(paths);
    match std::fs::metadata(&path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => write_code(&path),
        Err(e) => Err(e),
    }
}

/// The cross-process lock, released when the file is dropped. Blocking:
/// the only other holder is the same short section in another daemon.
fn file_lock(paths: &TrustPaths) -> std::io::Result<std::fs::File> {
    let path = paths.trusted_hubs.with_file_name(LOCK_FILENAME);
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    file.lock()?;
    Ok(file)
}

fn locked(paths: &TrustPaths) -> Result<std::fs::File, TrustError> {
    file_lock(paths).map_err(|e| {
        error(
            TrustErrorKind::Unavailable,
            format!("could not lock the trusted hubs file: {e}"),
        )
    })
}

fn unavailable_code(path: &Path, e: &std::io::Error) -> TrustError {
    error(
        TrustErrorKind::Unavailable,
        format!(
            "could not write a new enrolment code to {} ({e}); no code is accepted until \
             one can be written",
            path.display()
        ),
    )
}

fn check_code(paths: &TrustPaths, given: &str, gate: &mut Gate) -> Result<(), TrustError> {
    let path = code_path(paths);
    // Too many wrong codes and the replacement failed: none is accepted
    // until a new one is written.
    if *gate.wrong(&path) >= MAX_WRONG {
        write_code(&path).map_err(|e| unavailable_code(&path, &e))?;
        *gate.wrong(&path) = 0;
        return Err(error(
            TrustErrorKind::Unauthorized,
            format!(
                "too many wrong enrolment codes; a new one was written to {}",
                path.display()
            ),
        ));
    }
    let stored = match std::fs::read_to_string(&path) {
        Ok(stored) => stored,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            write_code(&path).map_err(|e| unavailable_code(&path, &e))?;
            return Err(error(
                TrustErrorKind::Unauthorized,
                format!(
                    "there was no enrolment code; one was just written to {}",
                    path.display()
                ),
            ));
        }
        Err(e) => {
            return Err(error(
                TrustErrorKind::Unavailable,
                format!(
                    "the enrolment code at {} is unreadable: {e}",
                    path.display()
                ),
            ))
        }
    };
    let expected = normalize(&stored);
    if expected.is_empty() {
        write_code(&path).map_err(|e| unavailable_code(&path, &e))?;
        return Err(error(
            TrustErrorKind::Unauthorized,
            format!(
                "the enrolment code was empty; a new one was written to {}",
                path.display()
            ),
        ));
    }
    let typed = normalize(given);
    if bool::from(expected.ct_eq(&typed)) {
        return Ok(());
    }
    let wrong = gate.wrong(&path);
    *wrong += 1;
    if *wrong >= MAX_WRONG {
        // On failure the count stays, so every later attempt is refused
        // until a new code is written.
        write_code(&path).map_err(|e| unavailable_code(&path, &e))?;
        *gate.wrong(&path) = 0;
        return Err(error(
            TrustErrorKind::Unauthorized,
            format!(
                "wrong enrolment code; after {MAX_WRONG} wrong codes a new one was written to {}",
                path.display()
            ),
        ));
    }
    Err(error(
        TrustErrorKind::Unauthorized,
        format!("wrong enrolment code (read it from {})", path.display()),
    ))
}

/// Check the authority and, for a code, use it up: the code is replaced
/// before anything changes, and a failure to replace it refuses.
fn authorize(
    paths: &TrustPaths,
    authority: &Authority<'_>,
    gate: &mut Gate,
) -> Result<(), TrustError> {
    let Authority::Code(given) = authority else {
        return Ok(());
    };
    check_code(paths, given, gate)?;
    *gate.wrong(&code_path(paths)) = 0;
    write_code(&code_path(paths)).map_err(|e| {
        error(
            TrustErrorKind::Unavailable,
            format!("could not replace the used enrolment code ({e}); nothing changed"),
        )
    })
}

#[cfg(test)]
thread_local! {
    /// Fail the next trust-file write on this thread.
    static FAIL_SAVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn save(paths: &TrustPaths, hubs: &TrustedHubs) -> Result<(), TrustError> {
    #[cfg(test)]
    if FAIL_SAVE.with(|fail| fail.replace(false)) {
        return Err(error(
            TrustErrorKind::Unavailable,
            "could not write the trusted hubs file: test",
        ));
    }
    hubs.save(&paths.trusted_hubs).map_err(|e| {
        error(
            TrustErrorKind::Unavailable,
            format!("could not write the trusted hubs file: {e}"),
        )
    })
}

/// Trust a hub. Validation and conflicts are answered before the code is
/// looked at, so a mistyped key does not use the code up.
pub async fn add(
    paths: &TrustPaths,
    body: AddHub,
    authority: Authority<'_>,
) -> Result<Change, TrustError> {
    let Ok(node) = NodeId::parse(body.node_id.trim()) else {
        return Err(error(
            TrustErrorKind::Invalid,
            "node_id is not a Fleet node id",
        ));
    };
    let key = body.public_key.trim().to_owned();
    if !oa::valid_public_key(&key) {
        return Err(error(
            TrustErrorKind::Invalid,
            "public_key is not a P-256 public key",
        ));
    }
    let print = oa::fingerprint(&key);
    if !body.fingerprint.trim().eq_ignore_ascii_case(&print) {
        return Err(error(
            TrustErrorKind::Invalid,
            "the fingerprint does not match that key",
        ));
    }
    if crate::fleet::load_or_create_node_id(&paths.node_id).is_ok_and(|own| own == node) {
        return Err(error(
            TrustErrorKind::Invalid,
            "this host already trusts its own dashboard",
        ));
    }
    let label: String = body
        .label
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let label = label.trim().to_owned();
    let mut gate = GATE.lock().await;
    let _lock = locked(paths)?;
    let mut hubs = load(paths)?;
    let existing = hubs.find(&node).cloned();
    let replaced = existing
        .as_ref()
        .filter(|hub| hub.public_key != key)
        .map(|hub| oa::fingerprint(&hub.public_key));
    if let Some(old) = &replaced {
        if !body.replace {
            return Err(error(
                TrustErrorKind::Conflict,
                format!(
                    "hub {node} is already trusted with key {old}; replacing its key needs \
                     --replace (replace: true)"
                ),
            ));
        }
    }
    authorize(paths, &authority, &mut gate)?;
    hubs.hubs.retain(|hub| hub.node_id != node);
    let label = if !label.is_empty() {
        label
    } else if let Some(hub) = &existing {
        hub.label.clone()
    } else {
        node.to_string()
    };
    let added_at = match (&existing, &replaced) {
        (Some(hub), None) => hub.added_at,
        _ => time::OffsetDateTime::now_utc().unix_timestamp(),
    };
    hubs.hubs.push(TrustedHub {
        node_id: node.clone(),
        public_key: key,
        label,
        added_at,
    });
    save(paths, &hubs)?;
    let mut audit = json!({
        "action": "fleet_hub_trusted",
        "node_id": node,
        "fingerprint": print,
        "source": authority.source(),
    });
    if let Some(old) = replaced {
        audit["replaced_fingerprint"] = json!(old);
    }
    Ok(Change { hubs, audit })
}

/// Stop trusting a hub.
pub async fn remove(
    paths: &TrustPaths,
    node: &str,
    authority: Authority<'_>,
) -> Result<Change, TrustError> {
    let node = node.trim();
    let mut gate = GATE.lock().await;
    let _lock = locked(paths)?;
    let mut hubs = load(paths)?;
    let Some(old) = hubs
        .hubs
        .iter()
        .find(|hub| hub.node_id.as_str() == node)
        .map(|hub| oa::fingerprint(&hub.public_key))
    else {
        return Err(error(TrustErrorKind::NotFound, "no such trusted hub"));
    };
    authorize(paths, &authority, &mut gate)?;
    hubs.hubs.retain(|hub| hub.node_id.as_str() != node);
    save(paths, &hubs)?;
    let audit = json!({
        "action": "fleet_hub_untrusted",
        "node_id": node,
        "fingerprint": old,
        "source": authority.source(),
    });
    Ok(Change { hubs, audit })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> (tempfile::TempDir, TrustPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = TrustPaths::in_dir(dir.path(), dir.path().join("host-id"));
        (dir, paths)
    }

    fn code(paths: &TrustPaths) -> String {
        std::fs::read_to_string(code_path(paths))
            .unwrap()
            .trim()
            .to_owned()
    }

    fn hub(seed: u8, replace: bool) -> (NodeId, AddHub) {
        let key = oa::HubKey::from_seed(seed).public_key();
        let node = NodeId::generate();
        let body = AddHub {
            node_id: node.to_string(),
            fingerprint: oa::fingerprint(&key),
            public_key: key,
            label: Some("mini".into()),
            replace,
        };
        (node, body)
    }

    #[test]
    fn codes_are_eight_crockford_characters_and_compare_loosely() {
        let code = generate();
        assert_eq!(code.len(), 9);
        assert_eq!(&code[4..5], "-");
        assert!(code
            .chars()
            .filter(|c| *c != '-')
            .all(|c| ALPHABET.contains(&u8::try_from(c).unwrap())));
        assert_eq!(normalize("ab0l-1oxy"), normalize("AB01 10XY"));
        assert_ne!(generate(), generate());
    }

    #[tokio::test]
    async fn the_code_is_used_up_by_a_change_and_never_reused() {
        let (_dir, paths) = paths();
        ensure_code(&paths).unwrap();
        let first = code(&paths);
        let (node, body) = hub(3, false);
        let change = add(&paths, body.clone(), Authority::Code(&first.to_lowercase()))
            .await
            .unwrap();
        assert_eq!(change.hubs.hubs.len(), 1);
        assert_eq!(change.audit["source"], "cli");
        let second = code(&paths);
        assert_ne!(first, second, "a used code is replaced");
        // Replaying the used code changes nothing.
        let replay = remove(&paths, node.as_str(), Authority::Code(&first))
            .await
            .unwrap_err();
        assert_eq!(replay.kind, TrustErrorKind::Unauthorized);
        assert!(!replay.message.contains(&second));
        assert_eq!(load(&paths).unwrap().hubs.len(), 1);
        let gone = remove(&paths, node.as_str(), Authority::Code(&second))
            .await
            .unwrap();
        assert!(gone.hubs.hubs.is_empty());
        assert_eq!(gone.audit["action"], "fleet_hub_untrusted");
    }

    #[tokio::test]
    async fn wrong_codes_change_nothing_and_three_replace_the_code() {
        let (_dir, paths) = paths();
        ensure_code(&paths).unwrap();
        let first = code(&paths);
        for attempt in 1..=MAX_WRONG {
            let (_, body) = hub(4, false);
            let refused = add(&paths, body, Authority::Code("0000-0000"))
                .await
                .unwrap_err();
            assert_eq!(refused.kind, TrustErrorKind::Unauthorized);
            assert!(!refused.message.contains(&first));
            if attempt < MAX_WRONG {
                assert_eq!(code(&paths), first);
            }
        }
        assert_ne!(code(&paths), first, "guessing is cut off");
        assert!(load(&paths).unwrap().hubs.is_empty());
        let (_, body) = hub(4, false);
        assert!(add(&paths, body, Authority::Code("")).await.is_err());
    }

    #[tokio::test]
    async fn a_bad_fingerprint_or_key_is_refused_before_the_code_is_used() {
        let (_dir, paths) = paths();
        ensure_code(&paths).unwrap();
        let first = code(&paths);
        let (_, mut body) = hub(5, false);
        body.fingerprint = "0000-0000-0000-0000".into();
        let refused = add(&paths, body.clone(), Authority::Code(&first))
            .await
            .unwrap_err();
        assert_eq!(refused.kind, TrustErrorKind::Invalid);
        assert!(refused.message.contains("fingerprint"));
        body.public_key = "not a key".into();
        assert_eq!(
            add(&paths, body, Authority::Code(&first))
                .await
                .unwrap_err()
                .kind,
            TrustErrorKind::Invalid
        );
        assert_eq!(code(&paths), first, "the code is still good");
        assert!(load(&paths).unwrap().hubs.is_empty());
    }

    #[tokio::test]
    async fn replacing_a_hubs_key_must_be_explicit() {
        let (_dir, paths) = paths();
        let (node, body) = hub(6, false);
        add(&paths, body.clone(), Authority::Operator)
            .await
            .unwrap();
        // The same key again only updates the label.
        let same = AddHub {
            label: Some("renamed".into()),
            ..body.clone()
        };
        let change = add(&paths, same, Authority::Operator).await.unwrap();
        assert_eq!(change.hubs.hubs[0].label, "renamed");
        let other = oa::HubKey::from_seed(9).public_key();
        let swap = AddHub {
            node_id: node.to_string(),
            fingerprint: oa::fingerprint(&other),
            public_key: other.clone(),
            label: None,
            replace: false,
        };
        let refused = add(&paths, swap.clone(), Authority::Operator)
            .await
            .unwrap_err();
        assert_eq!(refused.kind, TrustErrorKind::Conflict);
        assert_eq!(
            load(&paths).unwrap().find(&node).unwrap().public_key,
            body.public_key
        );
        let change = add(
            &paths,
            AddHub {
                replace: true,
                ..swap
            },
            Authority::Operator,
        )
        .await
        .unwrap();
        assert_eq!(change.hubs.find(&node).unwrap().public_key, other);
        assert_eq!(change.hubs.find(&node).unwrap().label, "renamed");
        assert_eq!(
            change.audit["replaced_fingerprint"],
            oa::fingerprint(&body.public_key)
        );
    }

    #[tokio::test]
    async fn a_code_that_cannot_be_replaced_changes_nothing() {
        let (dir, paths) = paths();
        ensure_code(&paths).unwrap();
        let first = code(&paths);
        // A read-only directory refuses the replacement's temporary file;
        // the lock file exists already, so only the replacement fails.
        drop(file_lock(&paths).unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let file = code_path(&paths);
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
            let (_, body) = hub(7, false);
            let refused = add(&paths, body, Authority::Code(&first)).await;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            let refused = refused.unwrap_err();
            assert_eq!(refused.kind, TrustErrorKind::Unavailable, "{refused}");
            assert!(
                refused.message.contains("replace the used enrolment code"),
                "{refused}"
            );
            assert!(load(&paths).unwrap().hubs.is_empty());
            assert_eq!(code(&paths), first);
        }
    }

    #[tokio::test]
    async fn removing_an_unknown_hub_does_not_use_the_code() {
        let (_dir, paths) = paths();
        ensure_code(&paths).unwrap();
        let first = code(&paths);
        let missing = remove(&paths, NodeId::generate().as_str(), Authority::Code(&first))
            .await
            .unwrap_err();
        assert_eq!(missing.kind, TrustErrorKind::NotFound);
        assert_eq!(code(&paths), first);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_code_authorizes_one_change_however_many_race() {
        let (_dir, paths) = paths();
        ensure_code(&paths).unwrap();
        let first = code(&paths);
        let tasks: Vec<_> = (0..6u8)
            .map(|seed| {
                let paths = paths.clone();
                let first = first.clone();
                tokio::spawn(async move {
                    let (_, body) = hub(30 + seed, false);
                    add(&paths, body, Authority::Code(&first)).await.is_ok()
                })
            })
            .collect();
        let mut won = 0;
        for task in tasks {
            won += usize::from(task.await.unwrap());
        }
        assert_eq!(won, 1);
        assert_eq!(load(&paths).unwrap().hubs.len(), 1);
    }

    /// Another process (python's `flock`, the same lock std takes) holds
    /// the lock: a change waits for it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn another_process_holding_the_lock_is_waited_for() {
        use std::io::BufRead as _;
        let (_dir, paths) = paths();
        drop(file_lock(&paths).unwrap());
        let lock = paths.trusted_hubs.with_file_name(LOCK_FILENAME);
        let Ok(mut holder) = std::process::Command::new("python3")
            .arg("-c")
            .arg("import fcntl,sys\nf=open(sys.argv[1],'a')\nfcntl.flock(f,fcntl.LOCK_EX)\nprint('locked',flush=True)\nsys.stdin.read()")
            .arg(&lock)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
        else {
            eprintln!("skipped: no python3 to hold the lock");
            return;
        };
        let mut line = String::new();
        std::io::BufReader::new(holder.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "locked");
        let waiting = {
            let paths = paths.clone();
            tokio::spawn(async move {
                let (_, body) = hub(40, false);
                add(&paths, body, Authority::Operator).await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !waiting.is_finished(),
            "the change did not wait for the lock"
        );
        assert!(load(&paths).unwrap().hubs.is_empty());
        drop(holder.stdin.take());
        holder.wait().unwrap();
        waiting.await.unwrap().unwrap();
        assert_eq!(load(&paths).unwrap().hubs.len(), 1);
    }

    #[tokio::test]
    async fn a_failed_trust_write_still_uses_the_code_up_and_changes_nothing() {
        let (_dir, paths) = paths();
        ensure_code(&paths).unwrap();
        let first = code(&paths);
        FAIL_SAVE.with(|fail| fail.set(true));
        let (_, body) = hub(41, false);
        let refused = add(&paths, body, Authority::Code(&first))
            .await
            .unwrap_err();
        assert_eq!(refused.kind, TrustErrorKind::Unavailable);
        assert!(load(&paths).unwrap().hubs.is_empty());
        assert_ne!(
            code(&paths),
            first,
            "the code was replaced before the write"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wrong_codes_replace_the_code_in_place_when_the_directory_is_read_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, paths) = paths();
        ensure_code(&paths).unwrap();
        drop(file_lock(&paths).unwrap());
        let first = code(&paths);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        for _ in 0..MAX_WRONG {
            let (_, body) = hub(42, false);
            assert!(add(&paths, body, Authority::Code("0000-0000"))
                .await
                .is_err());
        }
        let replaced = code(&paths);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // The file is the record every daemon reads: the old code is dead
        // everywhere, not only in this process.
        assert_ne!(replaced, first);
        assert_eq!(replaced.len(), 9);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_code_file_that_cannot_be_rewritten_accepts_no_code() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, paths) = paths();
        ensure_code(&paths).unwrap();
        drop(file_lock(&paths).unwrap());
        let first = code(&paths);
        let file = code_path(&paths);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut kinds = Vec::new();
        for _ in 0..MAX_WRONG {
            let (_, body) = hub(43, false);
            kinds.push(
                add(&paths, body, Authority::Code("0000-0000"))
                    .await
                    .unwrap_err()
                    .kind,
            );
        }
        // Even the right code: a code that cannot be used up is never used.
        let (_, body) = hub(43, false);
        let right = add(&paths, body, Authority::Code(&first)).await;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(kinds.last(), Some(&TrustErrorKind::Unavailable));
        assert_eq!(right.unwrap_err().kind, TrustErrorKind::Unavailable);
        assert!(load(&paths).unwrap().hubs.is_empty());
    }

    #[tokio::test]
    async fn an_empty_code_file_accepts_nothing_and_gets_a_new_code() {
        let (_dir, paths) = paths();
        std::fs::write(code_path(&paths), "\n").unwrap();
        let (_, body) = hub(44, false);
        let refused = add(&paths, body, Authority::Code("")).await.unwrap_err();
        assert_eq!(refused.kind, TrustErrorKind::Unauthorized);
        assert_eq!(code(&paths).len(), 9);
    }
}
