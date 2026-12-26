//! What must hold before a text may go to an external participant without the
//! owner reading it: who may turn that on, and what the text may not carry.
//!
//! The kinds of text that ask the owner are [`external_text_check`]'s; this
//! module decides which text it reads (everything the proposer wrote that the
//! participant sees) and which names it looks for. Whatever cannot be read
//! asks the owner.
use super::Payload;
use crate::external_text_check::{self as text_check, Finding};
use crate::fleet::{FleetSnapshot, FleetStore};
use std::{collections::BTreeSet, net::IpAddr, sync::Arc};

/// Proof that a request came from the owner's signed-in browser session. Only
/// [`Self::of`] makes one, and the store's setter takes one, so nothing else
/// (the dashboard token, a paired device, tendd's socket, an MCP tool or an
/// approval recorded for another device) can turn the setting on.
pub(in crate::dashboard) struct SignedInOwner(());

impl SignedInOwner {
    pub(in crate::dashboard) fn of(
        state: &crate::dashboard::server::AppState,
        headers: &axum::http::HeaderMap,
    ) -> Option<Self> {
        use crate::dashboard::operator::{authenticate, OperatorAuth};
        // A request that carries a bearer token (the dashboard's, a paired
        // device's or any other) is that token's, whatever cookie is beside
        // it.
        let bearer = headers
            .get_all(axum::http::header::AUTHORIZATION)
            .iter()
            .any(|value| {
                value
                    .as_bytes()
                    .get(..6)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case(b"bearer"))
            });
        if bearer {
            return None;
        }
        match authenticate(state.config.token.as_deref(), &state.operator, headers)? {
            OperatorAuth::Session => Some(Self(())),
            OperatorAuth::Bearer => None,
        }
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn for_test() -> Self {
        Self(())
    }
}

/// The text check's word that one payload may go unread, by its hash.
pub(in crate::dashboard) struct Cleared(String);

impl Cleared {
    pub(super) fn covers(&self, payload: &Payload) -> bool {
        self.0 == payload.approval_hash()
    }

    #[cfg(test)]
    pub(super) fn for_test(payload: &Payload) -> Self {
        Self(payload.approval_hash())
    }
}

/// Why a text asks the owner. Neither form repeats the text.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::dashboard) enum Asks {
    Found(BTreeSet<Finding>),
    /// The text could not be checked against every private name.
    CheckFailed,
}

impl Asks {
    /// As the API gives them: [`Finding`]'s own values, or `check_failed`.
    pub(super) fn values(&self) -> Vec<String> {
        match self {
            Self::Found(found) => found
                .iter()
                .filter_map(|finding| serde_json::to_value(finding).ok())
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect(),
            Self::CheckFailed => vec!["check_failed".to_owned()],
        }
    }

    /// As the approval card says them.
    pub(super) fn sentence(&self) -> String {
        match self {
            Self::Found(found) => {
                let labels: Vec<&str> = found.iter().map(|finding| finding.label()).collect();
                format!("it looks like it has {}", labels.join("; "))
            }
            Self::CheckFailed => {
                "it could not be checked: the name of your account, this computer or a Fleet host could not be read".to_owned()
            }
        }
    }
}

/// Every text field of an assignment, all of which the proposer writes and
/// the participant sees, or `None` for a payload that is not text only.
/// Taken apart without `..`, so a field added later does not compile until
/// it is put here. Ids are left out: Tend makes them.
fn written(payload: &Payload) -> Option<Vec<&str>> {
    match payload {
        Payload::Assignment {
            objective,
            acceptance_criteria,
            basis_revision,
            inputs,
            brief,
        } => {
            if basis_revision.is_some() || !inputs.is_empty() {
                return None;
            }
            let mut fields = vec![objective.as_str()];
            fields.extend(acceptance_criteria.iter().map(String::as_str));
            fields.extend(brief.as_deref());
            Some(fields)
        }
        Payload::Answer {
            request_id: _,
            body: _,
            answers_seq: _,
        }
        | Payload::Message { body: _ } => None,
    }
}

/// Check `payload` against `names`, the private names if all could be read.
/// Each field is checked alone and all of them together, so nothing passes by
/// being split between two.
pub(super) fn read(payload: &Payload, names: Option<&[String]>) -> Result<Cleared, Asks> {
    let (Some(fields), Some(names)) = (written(payload), names) else {
        return Err(Asks::CheckFailed);
    };
    if names.is_empty() || names.iter().any(|name| name.trim().is_empty()) {
        return Err(Asks::CheckFailed);
    }
    let mut found = text_check::check(&fields.join("\n"), names);
    for field in fields {
        found.extend(text_check::check(field, names));
    }
    if found.is_empty() {
        Ok(Cleared(payload.approval_hash()))
    } else {
        Err(Asks::Found(found))
    }
}

/// Where the names of the owner's account and computers come from.
#[derive(Clone, Default)]
pub(in crate::dashboard) struct PrivateNames {
    fleet: Option<Arc<FleetStore>>,
    /// Stands in for what this host says, in a test.
    #[cfg(test)]
    pub(super) fixed: Option<Fixed>,
}

/// What [`PrivateNames::read`] answers in a test.
#[cfg(test)]
#[derive(Clone)]
pub(super) struct Fixed(pub(super) Option<Vec<String>>);

impl PrivateNames {
    pub(super) fn new(fleet: Option<Arc<FleetStore>>) -> Self {
        Self {
            fleet,
            #[cfg(test)]
            fixed: None,
        }
    }

    /// The home folder's account name, this computer's host name and the
    /// Fleet hosts' names. `None` unless every one of them could be read; a
    /// daemon without a Fleet has none of the last kind.
    pub(super) async fn read(&self) -> Option<Vec<String>> {
        #[cfg(test)]
        if let Some(fixed) = &self.fixed {
            return fixed.0.clone();
        }
        let fleet = match &self.fleet {
            Some(store) => Some(store.snapshot().await),
            None => None,
        };
        gather(
            dirs::home_dir()
                .as_deref()
                .and_then(std::path::Path::file_name)
                .and_then(std::ffi::OsStr::to_str),
            crate::fleet::local_hostname().as_deref(),
            fleet.as_ref(),
        )
    }
}

/// The host in an OpenSSH destination: `[ssh://][user@]host[:port]`.
fn ssh_host(target: &str) -> &str {
    let target = target.strip_prefix("ssh://").unwrap_or(target);
    let host = target.rsplit_once('@').map_or(target, |(_, host)| host);
    if let Some((host, _)) = host.strip_prefix('[').and_then(|h| h.split_once(']')) {
        return host;
    }
    match host.split_once(':') {
        // More than one colon is a bare IPv6 address.
        Some((name, port)) if !port.contains(':') => name,
        _ => host,
    }
}

/// A host's name as it is and, for a dotted one, its first label: people
/// write `box` for `box.example`. An address has no such label.
fn host_names(name: &str, into: &mut Vec<String>) -> Option<()> {
    let name = name.trim().trim_end_matches('.');
    if name.is_empty() {
        return None;
    }
    into.push(name.to_owned());
    if name.parse::<IpAddr>().is_err() {
        if let Some((label, _)) = name.split_once('.').filter(|(label, _)| !label.is_empty()) {
            into.push(label.to_owned());
        }
    }
    Some(())
}

fn gather(
    account: Option<&str>,
    host: Option<&str>,
    fleet: Option<&FleetSnapshot>,
) -> Option<Vec<String>> {
    let mut names = Vec::new();
    names.push(account.map(str::trim).filter(|a| !a.is_empty())?.to_owned());
    host_names(host?, &mut names)?;
    if let Some(fleet) = fleet {
        // tendd's own node is always in its Fleet: a Fleet without it has not
        // been read.
        if !fleet.hosts.iter().any(|host| host.local) {
            return None;
        }
        for host in &fleet.hosts {
            // The local node's alias and target are the word "local", not a
            // name; its host name is.
            if !host.local {
                host_names(&host.alias, &mut names)?;
                host_names(ssh_host(&host.ssh_target), &mut names)?;
            }
            // What the host itself reports, once it has connected. Until then
            // its names are the two it is configured by.
            if let Some(reported) = &host.hostname {
                host_names(reported, &mut names)?;
            }
        }
    }
    names.sort();
    names.dedup();
    Some(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names() -> Vec<String> {
        vec!["alice".into(), "alice-mini".into()]
    }

    fn assignment(objective: &str, criteria: [&str; 2], brief: Option<&str>) -> Payload {
        Payload::Assignment {
            objective: objective.into(),
            acceptance_criteria: criteria.map(Into::into).to_vec(),
            basis_revision: None,
            inputs: vec![],
            brief: brief.map(Into::into),
        }
    }

    #[test]
    fn a_secret_in_any_field_is_found() {
        const PLAIN: &str = "Which design is simpler?";
        const SECRET: &str = "password: hunter2";
        let names = names();
        let clean = assignment(PLAIN, [PLAIN, PLAIN], Some(PLAIN));
        assert!(read(&clean, Some(&names)).is_ok_and(|cleared| cleared.covers(&clean)));
        for payload in [
            assignment(SECRET, [PLAIN, PLAIN], Some(PLAIN)),
            assignment(PLAIN, [SECRET, PLAIN], Some(PLAIN)),
            assignment(PLAIN, [PLAIN, SECRET], Some(PLAIN)),
            assignment(PLAIN, [PLAIN, PLAIN], Some(SECRET)),
        ] {
            let Err(asks) = read(&payload, Some(&names)) else {
                panic!("passed: {payload:?}");
            };
            assert_eq!(asks.values(), ["secret"]);
            assert!(!asks.sentence().contains("hunter2"));
        }
        // Split between two fields, and too long only together.
        let split = assignment("Call me on 010", ["1234", "5678"], None);
        let Err(asks) = read(&split, Some(&names)) else {
            panic!("a number split between fields passed");
        };
        assert_eq!(asks.values(), ["phone_or_id_number"]);
        let half = "a ".repeat(text_check::MAX_BYTES / 3);
        let long = assignment(&half, [&half, PLAIN], None);
        assert_eq!(
            read(&long, Some(&names)).map(|_| ()).unwrap_err().values(),
            ["too_long"]
        );
    }

    /// The check's word is for one payload only.
    #[test]
    fn clearing_one_payload_clears_no_other() {
        let cleared = read(&assignment("One", ["a", "b"], None), Some(&names())).unwrap();
        assert!(!cleared.covers(&assignment("Two", ["a", "b"], None)));
    }

    #[test]
    fn what_is_not_text_only_or_cannot_be_checked_asks() {
        let names = names();
        let text = assignment("One", ["a", "b"], None);
        let failed = |payload: &Payload, names: Option<&[String]>| {
            read(payload, names).map(|_| ()).unwrap_err() == Asks::CheckFailed
        };
        assert!(failed(&text, None));
        assert!(failed(&text, Some(&[])));
        assert!(failed(&text, Some(&["alice".into(), " ".into()])));
        for other in [
            json!({"type": "message", "body": "hi"}),
            json!({"type": "answer", "request_id": "r", "body": "hi", "answers_seq": 1}),
            json!({"type": "assignment", "objective": "o", "acceptance_criteria": ["c"],
                "basis_revision": "0123456789abcdef0123456789abcdef01234567"}),
            json!({"type": "assignment", "objective": "o", "acceptance_criteria": ["c"],
                "inputs": [{"kind": "repo", "url": "https://example.test/r"}]}),
        ] {
            let other: Payload = serde_json::from_value(other).unwrap();
            assert!(failed(&other, Some(&names)), "{other:?}");
        }
        assert_eq!(Asks::CheckFailed.values(), ["check_failed"]);
    }

    fn fleet(hosts: serde_json::Value) -> FleetSnapshot {
        let hosts: Vec<serde_json::Value> = hosts
            .as_array()
            .unwrap()
            .iter()
            .map(|host| {
                let mut full = json!({"labels": {}, "annotations": {}, "mode": "observe", "state": "disabled"});
                for (key, value) in host.as_object().unwrap() {
                    full[key] = value.clone();
                }
                full
            })
            .collect();
        serde_json::from_value(json!({"generated_at": "2026-01-01T00:00:00Z", "hosts": hosts}))
            .unwrap()
    }

    #[test]
    fn every_name_is_gathered_or_none() {
        let here = json!({"alias": "local", "local": true, "ssh_target": "local://", "hostname": "box.lan"});
        assert_eq!(
            gather(Some("alice"), Some("box.lan"), None).unwrap(),
            ["alice", "box", "box.lan"]
        );
        let all = fleet(json!([
            here,
            {"alias": "mini", "ssh_target": "someone@mini-ssh.example:2222"},
            {"alias": "far", "ssh_target": "ssh://192.0.2.7", "hostname": "far-away.example"},
        ]));
        let names = gather(Some("alice"), Some("box"), Some(&all)).unwrap();
        assert_eq!(
            names,
            [
                "192.0.2.7",
                "alice",
                "box",
                "box.lan",
                "far",
                "far-away",
                "far-away.example",
                "mini",
                "mini-ssh",
                "mini-ssh.example"
            ]
        );
        assert!(!names.iter().any(|name| name == "local"));

        assert_eq!(gather(None, Some("box"), None), None);
        assert_eq!(gather(Some(" "), Some("box"), None), None);
        assert_eq!(gather(Some("alice"), None, None), None);
        assert_eq!(gather(Some("alice"), Some(""), None), None);
        for broken in [
            json!([]),
            json!([{"alias": "mini", "ssh_target": "mini"}]),
            json!([here, {"alias": "", "ssh_target": "mini"}]),
            json!([here, {"alias": "mini", "ssh_target": "someone@"}]),
            json!([here, {"alias": "mini", "ssh_target": "mini", "hostname": ""}]),
        ] {
            assert_eq!(
                gather(Some("alice"), Some("box"), Some(&fleet(broken.clone()))),
                None,
                "{broken}"
            );
        }
        // A Fleet with only this computer is a whole one.
        assert!(gather(Some("alice"), Some("box"), Some(&fleet(json!([here])))).is_some());
    }

    #[test]
    fn an_ssh_destination_gives_its_host() {
        for (target, host) in [
            ("mini", "mini"),
            ("a@mini", "mini"),
            ("ssh://a@mini:22", "mini"),
            ("a@[fe80::1]:22", "fe80::1"),
            ("fe80::1", "fe80::1"),
        ] {
            assert_eq!(ssh_host(target), host, "{target}");
        }
    }
}
