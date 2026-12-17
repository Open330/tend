//! External participant boundaries. Stream A owns identity, engagements,
//! credentials and mutation keys; these tests pin every security boundary
//! the design assigns it, in both directions where it names both.
use super::{
    Action, External, InputLevel, ParticipantKind, DEFAULT_MAX_CONCURRENT, DEFAULT_STORAGE_BYTES,
};
use crate::dashboard::devices::Devices;

const KEY: super::RefreshKey = [3u8; 32];
const CLIENT: &str = "client-ref-abc";

fn store() -> std::sync::Arc<External> {
    External::memory()
}

/// Approve a participant and return `(participant_id, access_token,
/// refresh_token)`.
fn approve(ext: &External, name: &str) -> (String, String, String) {
    let (participant, cred) = ext
        .approve_participant(name, ParticipantKind::Agent, CLIENT, &KEY)
        .expect("store ok")
        .expect("under the participant cap");
    (participant.id, cred.access_token, cred.refresh_token)
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

// ---- Token prefixes and the two-directional validator separation ----

#[test]
fn input_level_parse_public_rejects_unknown_values() {
    // #8: owner input is parsed strictly — an unknown spelling is refused, not
    // folded to the `excerpts` default (which shares more than `repo`).
    assert_eq!(InputLevel::parse_public("repo"), Some(InputLevel::Repo));
    assert_eq!(
        InputLevel::parse_public("excerpts"),
        Some(InputLevel::Excerpts)
    );
    assert_eq!(
        InputLevel::parse_public("private_repo"),
        Some(InputLevel::PrivateRepo)
    );
    // Wrong case or an unknown word is rejected, never silently `excerpts`.
    for bad in ["Repo", "REPO", "", "public", "private-repo", "excerpt"] {
        assert_eq!(
            InputLevel::parse_public(bad),
            None,
            "{bad:?} must be refused"
        );
    }
    // The stored form stays lenient (a future level folds to the default).
    assert_eq!(
        InputLevel::from_stored("something_new"),
        InputLevel::Excerpts
    );
}

#[test]
fn external_access_token_authenticates_and_carries_the_participant() {
    let ext = store();
    let (id, access, _) = approve(&ext, "dots");
    let principal = ext
        .authenticate(Some(&bearer(&access)))
        .expect("live token");
    assert_eq!(principal.participant_id, id);
    assert_eq!(principal.name, "dots");
    assert!(access.starts_with("tex_"));
}

#[test]
fn a_device_token_is_refused_by_the_external_validator() {
    let ext = store();
    approve(&ext, "dots");
    // A device-shaped token (`tdv_`), and anything without `tex_`, is
    // refused before any lookup: a device token can never authenticate as
    // an external participant.
    for token in ["tdv_deadbeef", "ter_whatever", "nonsense", "tex"] {
        assert!(
            ext.authenticate(Some(&bearer(token))).is_none(),
            "{token} must not authenticate externally"
        );
    }
    assert!(ext.authenticate(None).is_none());
}

#[tokio::test]
async fn a_device_validator_refuses_an_external_token() {
    // The other direction: the device registry never admits a `tex_` token.
    let devices = Devices::memory();
    let ext = store();
    let (_, access, _) = approve(&ext, "dots");
    assert!(
        devices.authenticate(Some(&bearer(&access))).is_none(),
        "an external access token must not pass the device validator"
    );
    // And a device refresh token is not an external one.
    assert!(ext.authenticate(Some(&bearer("tdr_fam.0.x.tag"))).is_none());
}

// ---- engagement_for: the single gate, re-checked every call ----

#[test]
fn engagement_for_checks_participant_liveness_and_action() {
    let ext = store();
    let (id, access, _) = approve(&ext, "dots");
    let principal = ext.authenticate(Some(&bearer(&access))).unwrap();
    let engagement = ext
        .open_engagement(
            &id,
            "local",
            "ws",
            "work-1",
            i64::MAX,
            vec![Action::Converse, Action::TextResult],
            InputLevel::Excerpts,
            "owner",
        )
        .unwrap()
        .unwrap();
    // Defaults from the owner decision (2026-12-10).
    assert_eq!(engagement.max_concurrent, DEFAULT_MAX_CONCURRENT);
    assert_eq!(engagement.storage_bytes, DEFAULT_STORAGE_BYTES);
    assert_eq!(engagement.input_level, InputLevel::Excerpts);

    // An allowed action resolves.
    assert!(ext
        .engagement_for(
            &principal,
            &engagement.id,
            Action::Converse,
            "local",
            "ws",
            "work-1"
        )
        .is_ok());
    // An action the engagement does not allow is refused (403).
    assert_eq!(
        ext.engagement_for(
            &principal,
            &engagement.id,
            Action::Patch,
            "local",
            "ws",
            "work-1"
        )
        .unwrap_err(),
        super::EngagementError::ActionNotAllowed
    );
    // An unknown engagement is Unknown.
    assert_eq!(
        ext.engagement_for(
            &principal,
            "engagement_missing",
            Action::Converse,
            "local",
            "ws",
            "work-1"
        )
        .unwrap_err(),
        super::EngagementError::Unknown
    );
}

#[test]
fn an_engagement_is_bound_to_its_host_and_work() {
    // An engagement opened for one Work on one host does not resolve for any
    // other target: the mismatch is Unknown (it leaks nothing), so a
    // participant cannot reuse an engagement opened for Work A to act on B.
    let ext = store();
    let (id, access, _) = approve(&ext, "dots");
    let principal = ext.authenticate(Some(&bearer(&access))).unwrap();
    let engagement = ext
        .open_engagement(
            &id,
            "local",
            "ws",
            "work-1",
            i64::MAX,
            vec![Action::Converse],
            InputLevel::Excerpts,
            "owner",
        )
        .unwrap()
        .unwrap();
    // The right target resolves.
    assert!(ext
        .engagement_for(
            &principal,
            &engagement.id,
            Action::Converse,
            "local",
            "ws",
            "work-1"
        )
        .is_ok());
    // A wrong host, workspace or work each looks like a missing engagement.
    for (host, ws, work) in [
        ("other-host", "ws", "work-1"),
        ("local", "other-ws", "work-1"),
        ("local", "ws", "work-2"),
    ] {
        assert_eq!(
            ext.engagement_for(&principal, &engagement.id, Action::Converse, host, ws, work)
                .unwrap_err(),
            super::EngagementError::Unknown,
            "a {host}/{ws}/{work} mismatch must be Unknown"
        );
    }
}

#[test]
fn another_participants_engagement_is_indistinguishable_from_missing() {
    let ext = store();
    let (a_id, a_access, _) = approve(&ext, "dots");
    let (_b_id, b_access, _) = approve(&ext, "muse");
    let a = ext.authenticate(Some(&bearer(&a_access))).unwrap();
    let b = ext.authenticate(Some(&bearer(&b_access))).unwrap();
    let e = ext
        .open_engagement(
            &a_id,
            "local",
            "ws",
            "work-1",
            i64::MAX,
            vec![Action::Converse],
            InputLevel::Excerpts,
            "owner",
        )
        .unwrap()
        .unwrap();
    // B cannot reach A's engagement; it looks like it does not exist.
    assert_eq!(
        ext.engagement_for(&b, &e.id, Action::Converse, "local", "ws", "work-1")
            .unwrap_err(),
        super::EngagementError::Unknown
    );
    assert!(ext
        .engagement_for(&a, &e.id, Action::Converse, "local", "ws", "work-1")
        .is_ok());
}

#[test]
fn a_revoked_engagement_refuses_the_next_call() {
    let ext = store();
    let (id, access, _) = approve(&ext, "dots");
    let principal = ext.authenticate(Some(&bearer(&access))).unwrap();
    let e = ext
        .open_engagement(
            &id,
            "local",
            "ws",
            "work-1",
            i64::MAX,
            vec![Action::Converse],
            InputLevel::Excerpts,
            "owner",
        )
        .unwrap()
        .unwrap();
    assert!(ext
        .engagement_for(&principal, &e.id, Action::Converse, "local", "ws", "work-1")
        .is_ok());
    assert!(ext.revoke_engagement(&e.id).unwrap());
    assert_eq!(
        ext.engagement_for(&principal, &e.id, Action::Converse, "local", "ws", "work-1")
            .unwrap_err(),
        super::EngagementError::Closed,
        "a revoked engagement is closed on the next call"
    );
    // Revoking again is a no-op (already closed).
    assert!(!ext.revoke_engagement(&e.id).unwrap());
}

#[test]
fn an_expired_engagement_is_closed() {
    let ext = store();
    let (id, access, _) = approve(&ext, "dots");
    let principal = ext.authenticate(Some(&bearer(&access))).unwrap();
    let e = ext
        .open_engagement(
            &id,
            "local",
            "ws",
            "work-1",
            i64::MAX,
            vec![Action::Converse],
            InputLevel::Excerpts,
            "owner",
        )
        .unwrap()
        .unwrap();
    // Move its expiry into the past.
    ext.expire_engagement(&e.id, i64::MAX);
    assert_eq!(
        ext.engagement_for(&principal, &e.id, Action::Converse, "local", "ws", "work-1")
            .unwrap_err(),
        super::EngagementError::Closed
    );
}

// ---- Revoking a participant stops its tokens and closes engagements ----

#[test]
fn revoking_a_participant_refuses_the_next_call() {
    let ext = store();
    let (id, access, _) = approve(&ext, "dots");
    let e = ext
        .open_engagement(
            &id,
            "local",
            "ws",
            "work-1",
            i64::MAX,
            vec![Action::Converse],
            InputLevel::Excerpts,
            "owner",
        )
        .unwrap()
        .unwrap();
    // Live before revoke.
    assert!(ext.authenticate(Some(&bearer(&access))).is_some());
    assert!(ext.revoke_participant(&id).unwrap());
    // Its token stops working (next call 401) and its engagement is closed.
    assert!(
        ext.authenticate(Some(&bearer(&access))).is_none(),
        "a revoked participant's token stops at once"
    );
    assert!(ext
        .engagements()
        .iter()
        .find(|g| g.id == e.id)
        .unwrap()
        .revoked_at
        .is_some());
    // A second revoke is a no-op.
    assert!(!ext.revoke_participant(&id).unwrap());
}

// ---- Token expiry ----

#[test]
fn an_expired_access_token_no_longer_authenticates() {
    let ext = store();
    let (id, access, _) = approve(&ext, "dots");
    assert!(ext.authenticate(Some(&bearer(&access))).is_some());
    ext.age_tokens(&id, super::tokens::ACCESS_TTL + 1);
    assert!(
        ext.authenticate(Some(&bearer(&access))).is_none(),
        "past its TTL the access token is refused; the client refreshes"
    );
}

// ---- Refresh family ----

#[test]
fn a_refresh_rotates_both_tokens_and_the_old_access_token_dies() {
    let ext = store();
    let (_, access0, refresh0) = approve(&ext, "dots");
    let super::Refresh::Issued {
        access_token: access1,
        refresh_token: refresh1,
        ..
    } = ext.refresh(&refresh0, CLIENT, &KEY)
    else {
        panic!("refresh should issue");
    };
    assert!(access1.starts_with("tex_") && refresh1.starts_with("ter_"));
    // The new access token works; the old one is gone.
    assert!(ext.authenticate(Some(&bearer(&access1))).is_some());
    assert!(ext.authenticate(Some(&bearer(&access0))).is_none());
}

#[test]
fn a_replayed_refresh_token_voids_the_whole_family() {
    let ext = store();
    let (id, _, refresh0) = approve(&ext, "dots");
    // Rotate once.
    let super::Refresh::Issued {
        refresh_token: refresh1,
        ..
    } = ext.refresh(&refresh0, CLIENT, &KEY)
    else {
        panic!("first refresh issues");
    };
    // Age past the retry grace, then present the replaced token again: a
    // replay. The family is voided.
    ext.age_tokens(&id, super::tokens::REUSE_GRACE + 1);
    assert!(matches!(
        ext.refresh(&refresh0, CLIENT, &KEY),
        super::Refresh::Reused
    ));
    // Even the current refresh token no longer works.
    assert!(matches!(
        ext.refresh(&refresh1, CLIENT, &KEY),
        super::Refresh::Invalid
    ));
}

#[test]
fn a_replaced_refresh_within_the_grace_is_only_refused() {
    let ext = store();
    let (_, _, refresh0) = approve(&ext, "dots");
    let super::Refresh::Issued {
        refresh_token: refresh1,
        ..
    } = ext.refresh(&refresh0, CLIENT, &KEY)
    else {
        panic!("first refresh issues");
    };
    // The client's own quick retry of the replaced token (within the grace)
    // is refused, not treated as a leak: the family survives.
    assert!(matches!(
        ext.refresh(&refresh0, CLIENT, &KEY),
        super::Refresh::Invalid
    ));
    assert!(matches!(
        ext.refresh(&refresh1, CLIENT, &KEY),
        super::Refresh::Issued { .. }
    ));
}

#[test]
fn another_clients_refresh_token_is_refused() {
    let ext = store();
    let (_, _, refresh0) = approve(&ext, "dots");
    assert!(matches!(
        ext.refresh(&refresh0, "a-different-client", &KEY),
        super::Refresh::Invalid
    ));
    // The right client still works.
    assert!(matches!(
        ext.refresh(&refresh0, CLIENT, &KEY),
        super::Refresh::Issued { .. }
    ));
}

#[test]
fn a_revoked_participants_refresh_token_is_refused() {
    let ext = store();
    let (id, _, refresh0) = approve(&ext, "dots");
    assert!(ext.revoke_participant(&id).unwrap());
    assert!(matches!(
        ext.refresh(&refresh0, CLIENT, &KEY),
        super::Refresh::Invalid
    ));
}

#[test]
fn a_device_refresh_token_is_not_an_external_one() {
    let ext = store();
    approve(&ext, "dots");
    // A `tdr_` token never parses as external, so it is Invalid, never a
    // family match.
    assert!(matches!(
        ext.refresh("tdr_fam.0.secret.tag", CLIENT, &KEY),
        super::Refresh::Invalid
    ));
}

// ---- Mutation keys: replay / conflict ----

#[test]
fn mutation_keys_replay_same_payload_and_conflict_on_change() {
    // Needs a durable store to record keys.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("external.sqlite3");
    let ext = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(External::open(Some(path)))
        .unwrap();
    let (id, _, _) = approve(&ext, "dots");
    let e = ext
        .open_engagement(
            &id,
            "local",
            "ws",
            "work-1",
            i64::MAX,
            vec![Action::TextResult],
            InputLevel::Excerpts,
            "owner",
        )
        .unwrap()
        .unwrap();
    // First time: fresh. Record its result under the reservation it hands.
    let super::Mutation::Fresh(token) =
        ext.remember_mutation(&e.id, Action::TextResult, "k1", b"payload-a")
    else {
        panic!("first call is fresh");
    };
    assert!(ext
        .record_mutation(&e.id, Action::TextResult, "k1", token, "receipt-1")
        .unwrap());
    // Same key, same payload: replay the earlier result, do not rerun.
    assert_eq!(
        ext.remember_mutation(&e.id, Action::TextResult, "k1", b"payload-a"),
        super::Mutation::Replay("receipt-1".into())
    );
    // Same key, different payload: conflict.
    assert_eq!(
        ext.remember_mutation(&e.id, Action::TextResult, "k1", b"payload-b"),
        super::Mutation::Conflict
    );
    // A different key is fresh again.
    assert!(matches!(
        ext.remember_mutation(&e.id, Action::TextResult, "k2", b"payload-a"),
        super::Mutation::Fresh(_)
    ));
}

/// The reservation token a `Fresh` must carry, or panic.
fn fresh_token(m: super::Mutation) -> u64 {
    match m {
        super::Mutation::Fresh(token) => token,
        other => panic!("expected Fresh, got {other:?}"),
    }
}

fn engage(ext: &External, participant_id: &str) -> String {
    ext.open_engagement(
        participant_id,
        "local",
        "ws",
        "work-1",
        i64::MAX,
        vec![Action::TextResult],
        InputLevel::Excerpts,
        "owner",
    )
    .unwrap()
    .unwrap()
    .id
}

#[test]
fn a_reserved_mutation_is_in_flight_until_its_result_is_recorded() {
    // #2: remember_mutation reserves the key atomically. A concurrent retry
    // with the same key and payload sees it in flight — the first call is
    // still running — rather than running the op a second time; once the
    // result is recorded, the retry replays it.
    let ext = store();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"payload-a"));
    // Before the result is recorded, the same key is in flight, not Fresh.
    assert_eq!(
        ext.remember_mutation(&eid, Action::TextResult, "k1", b"payload-a"),
        super::Mutation::InFlight,
        "a second caller must not get Fresh while the op is in flight"
    );
    // A different payload under a reserved key still conflicts.
    assert_eq!(
        ext.remember_mutation(&eid, Action::TextResult, "k1", b"payload-b"),
        super::Mutation::Conflict
    );
    assert!(ext
        .record_mutation(&eid, Action::TextResult, "k1", token, "receipt-1")
        .unwrap());
    assert_eq!(
        ext.remember_mutation(&eid, Action::TextResult, "k1", b"payload-a"),
        super::Mutation::Replay("receipt-1".into())
    );
}

#[test]
fn an_abandoned_reservation_is_re_reserved_after_its_ttl() {
    // The crash-safety trade-off: a reservation whose result is never
    // recorded (the op crashed between reserve and record) blocks retries
    // only until RESERVATION_TTL. The clock is injected, so this is
    // deterministic — no sleeping. Still exactly one Fresh per live
    // reservation: the stale one is taken over in place, not duplicated.
    let ext = store();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let ttl = super::RESERVATION_TTL;
    let t0 = 1_000_000;
    // Reserve at t0 and never record a result (the op "crashed").
    let stale = fresh_token(ext.remember_mutation_at_test(
        &eid,
        Action::TextResult,
        "k1",
        b"payload-a",
        t0,
    ));
    // Just before the TTL the reservation still blocks: InFlight.
    assert_eq!(
        ext.remember_mutation_at_test(&eid, Action::TextResult, "k1", b"payload-a", t0 + ttl - 1),
        super::Mutation::InFlight,
        "a reservation blocks retries until its TTL"
    );
    // At the TTL the reservation is abandoned; the next caller re-reserves it
    // and gets Fresh — even with a different payload (the earlier op recorded
    // nothing, so there is nothing to conflict with). Its token is newer.
    let fresh = fresh_token(ext.remember_mutation_at_test(
        &eid,
        Action::TextResult,
        "k1",
        b"payload-b",
        t0 + ttl,
    ));
    assert!(
        fresh > stale,
        "a re-reserve bumps the reservation generation"
    );
    // #5 slow-call-after-TTL: the original slow call finally finishes and
    // tries to record under its now-superseded token. It must write nothing,
    // so a later retry never gets a result for the wrong payload.
    assert!(
        !ext.record_mutation(&eid, Action::TextResult, "k1", stale, "stale-receipt")
            .unwrap(),
        "a superseded reservation cannot record its result"
    );
    // The live reservation is still in flight (the stale write did not land).
    assert_eq!(
        ext.remember_mutation_at_test(&eid, Action::TextResult, "k1", b"payload-b", t0 + ttl + 1),
        super::Mutation::InFlight
    );
    // The owner of the live reservation records, and the new payload replays.
    assert!(ext
        .record_mutation(&eid, Action::TextResult, "k1", fresh, "receipt")
        .unwrap());
    assert_eq!(
        ext.remember_mutation_at_test(&eid, Action::TextResult, "k1", b"payload-b", t0 + ttl + 2),
        super::Mutation::Replay("receipt".into())
    );
}

#[test]
fn concurrent_reservations_hand_fresh_to_exactly_one_caller() {
    // #2: eight threads race the same key. The transition lock lets exactly
    // one win Fresh; the rest see InFlight (or a Replay, had one raced in
    // after a record). Two Fresh would mean the op ran twice.
    use std::sync::Arc;
    let ext = store();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let ext = Arc::clone(&ext);
            let eid = eid.clone();
            std::thread::spawn(move || {
                ext.remember_mutation(&eid, Action::TextResult, "race", b"payload")
            })
        })
        .collect();
    let fresh = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|m| matches!(m, super::Mutation::Fresh(_)))
        .count();
    assert_eq!(fresh, 1, "exactly one caller may win Fresh for one key");
}

#[test]
fn oversized_mutation_keys_and_results_are_refused() {
    // #9: a key longer than the cap is rejected outright, and a result over
    // the size cap is refused by record_mutation.
    let ext = store();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let long_key = "k".repeat(super::MAX_MUTATION_KEY_LEN + 1);
    assert_eq!(
        ext.remember_mutation(&eid, Action::TextResult, &long_key, b"p"),
        super::Mutation::Rejected
    );
    let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"));
    let big = "x".repeat(super::MAX_MUTATION_RESULT_BYTES + 1);
    assert!(
        ext.record_mutation(&eid, Action::TextResult, "k1", token, &big)
            .is_err(),
        "an oversized result is refused"
    );
}

// ---- Revocation is durable-first and fails hard ----

/// A durable store in a temp dir, with its runtime, for the durability tests.
fn durable() -> (
    tempfile::TempDir,
    tokio::runtime::Runtime,
    std::sync::Arc<External>,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("external.sqlite3");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let ext = rt.block_on(External::open(Some(path))).unwrap();
    (dir, rt, ext)
}

#[test]
fn startup_skips_a_revoked_participant_even_if_its_credential_lingers() {
    // Finding #1: the revoked marker (not the credential delete) is the durable
    // authority. If the marker commits but the credential cleanup never ran, a
    // restart must still refuse the credential — startup skips revoked
    // participants (and their credentials). Here the credential row is left on
    // disk deliberately; the reopened store must not honor it.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("external.sqlite3");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let access = {
        let ext = rt.block_on(External::open(Some(path.clone()))).unwrap();
        let (id, access, _) = approve(&ext, "dots");
        assert!(ext.authenticate(Some(&bearer(&access))).is_some());
        drop(ext);
        // Simulate "marker committed, cleanup never ran": mark the participant
        // revoked on disk but leave its credential row in place.
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE participants SET revoked_at = 1 WHERE id = ?1",
                [&id],
            )
            .unwrap();
        access
    };
    let reopened = rt.block_on(External::open(Some(path))).unwrap();
    assert!(
        reopened.authenticate(Some(&bearer(&access))).is_none(),
        "a revoked participant's lingering credential is skipped at startup"
    );
}

#[test]
fn a_failed_participant_revoke_fails_closed_and_the_retry_relands_it() {
    // Finding #1: a durable revoke whose marker write fails returns the store
    // error (the owner's CLI exits non-zero and asks for a retry), never a
    // silent success. The in-memory authority is dropped at once (fail closed),
    // and a retry by the owner re-attempts the marker until it lands (the
    // in-memory revoke does not short-circuit the retry).
    let (dir, rt, ext) = durable();
    let (id, access, _) = approve(&ext, "dots");
    let _e = engage(&ext, &id);
    assert!(ext.authenticate(Some(&bearer(&access))).is_some());
    // The next durable write (the revoked marker) fails. revoke returns the
    // error — never Ok(false).
    ext.fail_next_writes_for_test(1);
    assert!(
        ext.revoke_participant(&id).is_err(),
        "a failed durable revoke surfaces the error, not a silent success"
    );
    // Fail closed: the token stops working immediately, even though the durable
    // row did not change yet.
    assert!(
        ext.authenticate(Some(&bearer(&access))).is_none(),
        "the credential is refused at once"
    );
    // The retry re-attempts the durable marker (not Ok(false)) and lands it.
    assert!(
        ext.revoke_participant(&id).unwrap(),
        "the retry re-attempts the durable write and succeeds"
    );
    // After the durable write lands, a reopen keeps the participant revoked.
    let path = dir.path().join("external.sqlite3");
    drop(ext);
    let reopened = rt.block_on(External::open(Some(path))).unwrap();
    assert!(
        reopened.authenticate(Some(&bearer(&access))).is_none(),
        "the revoke survived the restart"
    );
}

#[test]
fn a_failed_engagement_revoke_fails_closed_and_the_retry_relands_it() {
    // Finding #1, engagement level: same durable-first, retry-relands contract.
    let (dir, rt, ext) = durable();
    let (id, access, _) = approve(&ext, "dots");
    let principal = ext.authenticate(Some(&bearer(&access))).unwrap();
    let eid = engage(&ext, &id);
    ext.fail_next_writes_for_test(1);
    assert!(ext.revoke_engagement(&eid).is_err());
    // Fail closed: the engagement refuses the next call at once.
    assert_eq!(
        ext.engagement_for(
            &principal,
            &eid,
            Action::TextResult,
            "local",
            "ws",
            "work-1"
        )
        .unwrap_err(),
        super::EngagementError::Closed
    );
    // The retry re-attempts the durable write and lands it.
    assert!(ext.revoke_engagement(&eid).unwrap());
    let path = dir.path().join("external.sqlite3");
    drop(ext);
    let reopened = rt.block_on(External::open(Some(path))).unwrap();
    let principal = reopened.authenticate(Some(&bearer(&access))).unwrap();
    assert_eq!(
        reopened
            .engagement_for(
                &principal,
                &eid,
                Action::TextResult,
                "local",
                "ws",
                "work-1"
            )
            .unwrap_err(),
        super::EngagementError::Closed,
        "the engagement revoke survived the restart"
    );
}

#[test]
fn record_mutation_refuses_an_expired_engagement_mid_flight() {
    // Finding #3: record_mutation checks engagement liveness (revoked or
    // expired) under the same lock it checks reservation ownership, so a slow
    // in-flight call cannot commit a result after the engagement is no longer
    // live. Expiry is the case that genuinely retains the reservation: expiry
    // does not revoke (nothing drops the reservation) and the sweep may not
    // have run yet, so without this liveness check the completion would write.
    let ext = store();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    // Reserve while the engagement is live.
    let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"));
    // The engagement expires before the op finishes (the reservation stays in
    // memory — expiry only moves expires_at, it does not revoke or sweep).
    ext.expire_engagement(&eid, i64::MAX);
    // The completion still owns the reservation, but the engagement is no
    // longer live: record refuses rather than committing the result.
    assert!(
        !ext.record_mutation(&eid, Action::TextResult, "k1", token, "late")
            .unwrap(),
        "a result cannot commit into an expired engagement, even owning the reservation"
    );
    // The in-memory result stays unrecorded (nothing was written).
    assert_eq!(ext.engagement_result_bytes(&eid), 0);
}

#[test]
fn a_replay_void_commits_the_tombstone_before_deleting_credentials() {
    // Finding #2: the replay void writes the tombstone in its own transaction
    // *before* the credential delete, so a failed delete cannot roll the
    // tombstone back. Startup treats a tombstoned family as void even if its
    // credential row lingered. Here the credential delete is made to fail
    // after the tombstone commits; the void still survives a restart.
    let (dir, rt, ext) = durable();
    let (id, access0, refresh0) = approve(&ext, "dots");
    let super::Refresh::Issued { .. } = ext.refresh(&refresh0, CLIENT, &KEY) else {
        panic!("first refresh issues");
    };
    ext.age_tokens(&id, super::tokens::REUSE_GRACE + 1);
    // The cleanup (credential delete) fails after the tombstone has committed:
    // the void reports a store error, but the tombstone is already durable.
    ext.fail_next_family_cleanup_for_test();
    assert!(matches!(
        ext.refresh(&refresh0, CLIENT, &KEY),
        super::Refresh::Storage(_)
    ));
    // Fail closed: the old access token is dead in memory at once.
    assert!(ext.authenticate(Some(&bearer(&access0))).is_none());
    // The tombstone committed before the failed delete: a reopen loads it and
    // skips the (still-present) credential row, so the family stays dead.
    let path = dir.path().join("external.sqlite3");
    drop(ext);
    let reopened = rt.block_on(External::open(Some(path))).unwrap();
    assert!(
        reopened.authenticate(Some(&bearer(&access0))).is_none(),
        "the tombstone survived the failed credential delete across a restart"
    );
}

#[test]
fn a_failed_replay_void_is_denied_in_memory_and_retried_until_durable() {
    // Round-4 finding 2: if the tombstone write itself fails, the family must
    // NOT be dropped from memory. It stays denied in memory (every token stops
    // working at once) and every refresh re-attempts the tombstone until it
    // lands, so a transient store failure is recovered without a restart and
    // the current refresh token can never rotate again.
    let (dir, rt, ext) = durable();
    let (id, access0, refresh0) = approve(&ext, "dots");
    // Rotate once so the old refresh token becomes a replayable prior token.
    let super::Refresh::Issued {
        refresh_token: refresh1,
        ..
    } = ext.refresh(&refresh0, CLIENT, &KEY)
    else {
        panic!("first refresh issues");
    };
    ext.age_tokens(&id, super::tokens::REUSE_GRACE + 1);
    // The tombstone write fails on the replay AND on the first retry (two
    // injected failures), so we can observe the current token refused while the
    // void is still pending before it finally lands.
    ext.fail_next_writes_for_test(2);
    assert!(matches!(
        ext.refresh(&refresh0, CLIENT, &KEY),
        super::Refresh::Storage(_)
    ));
    // Fail closed at once: neither the old access token nor the *current* valid
    // refresh token works while the void is pending.
    assert!(
        ext.authenticate(Some(&bearer(&access0))).is_none(),
        "a denied family's access token stops at once"
    );
    assert!(
        matches!(ext.refresh(&refresh1, CLIENT, &KEY), super::Refresh::Storage(_)),
        "the current refresh token cannot rotate while the void is pending; it retries the tombstone"
    );
    // The injected failures are spent, so the next retry lands the tombstone
    // and reports Reused.
    assert!(matches!(
        ext.refresh(&refresh1, CLIENT, &KEY),
        super::Refresh::Reused
    ));
    // The tombstone is durable now: a reopen keeps the whole family dead.
    let path = dir.path().join("external.sqlite3");
    drop(ext);
    let reopened = rt.block_on(External::open(Some(path))).unwrap();
    assert!(
        reopened.authenticate(Some(&bearer(&access0))).is_none(),
        "the voided family stays dead across the restart"
    );
    assert!(
        matches!(
            reopened.refresh(&refresh1, CLIENT, &KEY),
            super::Refresh::Invalid
        ),
        "no token in the voided family can rotate after the restart"
    );
}

#[test]
fn a_failed_revoke_cleanup_keeps_rows_for_the_sweep_and_a_repeat_revoke() {
    // Round-4 finding 3: a revoke's marker commits but its durable mutation
    // delete fails. The in-memory rows must be kept (not dropped before the
    // delete) so the periodic sweep can still find the now-revoked engagement
    // and retry, and a repeat revoke on the already-marked grant re-runs the
    // cleanup. Without this the stored results outlive the revoke for the whole
    // daemon uptime.
    let (_dir, _rt, ext) = durable();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"));
    assert!(ext
        .record_mutation(&eid, Action::TextResult, "k1", token, "r1")
        .unwrap());
    // The marker commits, the mutation delete fails: revoke still succeeds, but
    // the result rows are kept in memory (and on disk) for a retry.
    ext.fail_next_mutation_delete_for_test();
    assert!(
        ext.revoke_engagement(&eid).unwrap(),
        "the marker committed, so the revoke succeeded"
    );
    assert_eq!(
        ext.engagement_result_bytes(&eid),
        2,
        "the result rows are kept in memory until the durable delete lands"
    );
    // The periodic sweep finds the revoked (no-longer-live) engagement and
    // retries the delete, which now lands.
    assert_eq!(
        ext.sweep_expired_mutations(),
        1,
        "the sweep retries the cleanup"
    );
    assert_eq!(ext.engagement_result_bytes(&eid), 0);
}

#[test]
fn a_repeat_revoke_reruns_a_failed_cleanup() {
    // Round-4 finding 3, the repeat-revoke path: a repeat revoke on a grant
    // whose marker is already set but whose cleanup failed must re-run the
    // cleanup rather than skip it as a no-op.
    let (_dir, _rt, ext) = durable();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"));
    assert!(ext
        .record_mutation(&eid, Action::TextResult, "k1", token, "r1")
        .unwrap());
    ext.fail_next_mutation_delete_for_test();
    assert!(ext.revoke_engagement(&eid).unwrap());
    assert_eq!(ext.engagement_result_bytes(&eid), 2, "cleanup left pending");
    // A repeat revoke re-runs the cleanup (the delete lands this time).
    let _ = ext.revoke_engagement(&eid);
    assert_eq!(
        ext.engagement_result_bytes(&eid),
        0,
        "the repeat revoke re-ran the cleanup and the rows are gone"
    );
}

#[test]
fn the_sweep_keeps_records_of_an_in_memory_only_revoke_until_it_is_durable() {
    // Round-5 finding: a revoke whose marker write fails marks the engagement
    // revoked *in memory* only. The sweep must NOT use that in-memory flag to
    // delete the engagement's durable idempotency records — if it did, a
    // restart before a successful retry would reload the (still-active-on-disk)
    // grant *without* its replay protection, and a retried completed mutation
    // would get Fresh and run again.
    let (dir, rt, ext) = durable();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"));
    assert!(ext
        .record_mutation(&eid, Action::TextResult, "k1", token, "r1")
        .unwrap());
    // The revoke marker write fails: deny-in-memory, 503 to the owner, nothing
    // durable. (fail_next_writes fails the very first durable write — the
    // marker — so the engagement is revoked only in memory.)
    ext.fail_next_writes_for_test(1);
    assert!(
        ext.revoke_engagement(&eid).is_err(),
        "a failed marker write surfaces the store error"
    );
    // Storage has recovered (the injected failure is spent). The sweep runs but
    // must find nothing to clean: the engagement is not durably revoked and has
    // not expired, so its records stay on disk.
    assert_eq!(
        ext.sweep_expired_mutations(),
        0,
        "the sweep leaves an in-memory-only revoke's records in place"
    );
    assert_eq!(
        ext.engagement_result_bytes(&eid),
        2,
        "the durable idempotency record survives the sweep"
    );
    // A restart before a successful revoke retry reloads the grant from disk,
    // where its marker never committed — so the engagement is live again. Its
    // idempotency record must still be there, so a retry of the completed
    // mutation replays instead of receiving Fresh and running a second time.
    let path = dir.path().join("external.sqlite3");
    drop(ext);
    let reopened = rt.block_on(External::open(Some(path.clone()))).unwrap();
    assert_eq!(
        reopened.remember_mutation(&eid, Action::TextResult, "k1", b"p"),
        super::Mutation::Replay("r1".to_owned()),
        "after a restart the reloaded grant still replays its completed mutation, never Fresh"
    );
    // Now the owner's revoke retry lands the durable marker: the engagement is
    // durably revoked, so cleanup (and the sweep) may remove its records.
    assert!(
        reopened.revoke_engagement(&eid).unwrap(),
        "the retry commits the durable marker"
    );
    assert_eq!(
        reopened.engagement_result_bytes(&eid),
        0,
        "once durably revoked, the records are cleaned"
    );
}

#[test]
fn a_failed_expiry_sweep_keeps_the_rows_for_the_next_sweep() {
    // The expiry sweep deletes durably first and keeps the in-memory rows
    // of any engagement whose durable delete failed, so a later sweep retries
    // and the budget keeps counting the result until it is truly gone.
    let (_dir, _rt, ext) = durable();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"));
    assert!(ext
        .record_mutation(&eid, Action::TextResult, "k1", token, "r1")
        .unwrap());
    ext.expire_engagement(&eid, i64::MAX);
    // The durable delete fails: the sweep purges nothing and keeps the rows.
    ext.fail_next_writes_for_test(1);
    assert_eq!(
        ext.sweep_expired_mutations(),
        0,
        "a failed delete purges none"
    );
    assert_eq!(
        ext.engagement_result_bytes(&eid),
        2,
        "the result still counts against the budget until the delete lands"
    );
    // The next sweep retries and lands it.
    assert_eq!(ext.sweep_expired_mutations(), 1);
    assert_eq!(ext.engagement_result_bytes(&eid), 0);
}

#[test]
fn closing_an_engagement_purges_its_mutation_keys() {
    // #9: a closed engagement's keys are purged, so the table does not grow
    // without bound as engagements come and go. A revoked engagement is also
    // Closed to any later mutation (it never recreates a purged key — the
    // engagement-liveness gate, #6), so the purge is observed by its result
    // bytes falling to zero, not by a later Fresh.
    let ext = store();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"));
    assert!(ext
        .record_mutation(&eid, Action::TextResult, "k1", token, "r1")
        .unwrap());
    assert_eq!(ext.engagement_result_bytes(&eid), 2, "'r1' is two bytes");
    assert_eq!(
        ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"),
        super::Mutation::Replay("r1".into())
    );
    assert!(ext.revoke_engagement(&eid).unwrap());
    // The keys are gone from the mirror (nothing counts against the budget).
    assert_eq!(ext.engagement_result_bytes(&eid), 0);
    // And a late call for the now-closed engagement is refused, never Fresh:
    // it must not recreate a purged key under a dead engagement.
    assert_eq!(
        ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"),
        super::Mutation::Closed
    );
}

#[test]
fn a_mutation_on_a_dead_engagement_is_refused_never_recreated() {
    // #6: a slow call that passed authorization before a revoke must not be
    // able to recreate a purged idempotency key. remember_mutation checks the
    // engagement is live under the transition lock and refuses (Closed) the
    // moment it is revoked or expired — so no stale completion can write into a
    // key reborn at a reused generation.
    let ext = store();
    let (id, _, _) = approve(&ext, "dots");
    // A revoked engagement.
    let revoked = engage(&ext, &id);
    assert!(ext.revoke_engagement(&revoked).unwrap());
    assert_eq!(
        ext.remember_mutation(&revoked, Action::TextResult, "k1", b"p"),
        super::Mutation::Closed,
        "a revoked engagement reserves no new key"
    );
    // An expired engagement is refused the same way.
    let expired = engage(&ext, &id);
    ext.expire_engagement(&expired, i64::MAX);
    assert_eq!(
        ext.remember_mutation(&expired, Action::TextResult, "k1", b"p"),
        super::Mutation::Closed,
        "an expired engagement reserves no new key"
    );
    // An unknown engagement, too (it is not live).
    assert_eq!(
        ext.remember_mutation("engagement_missing", Action::TextResult, "k1", b"p"),
        super::Mutation::Closed
    );
}

#[test]
fn reservation_generations_are_globally_unique_not_per_key() {
    // #6: a reservation generation is drawn from a single monotonic sequence,
    // never restarted per key. Two different keys, and a key re-reserved after
    // its TTL, all take strictly increasing generations, so a stale completion
    // holding an older generation can never match a newer reservation — even on
    // a key that was purged and recreated. One injected clock throughout, so the
    // TTL arithmetic is deterministic.
    let ext = store();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let ttl = super::RESERVATION_TTL;
    let t0 = 2_000_000;
    let g1 = fresh_token(ext.remember_mutation_at_test(&eid, Action::TextResult, "k1", b"p", t0));
    let g2 = fresh_token(ext.remember_mutation_at_test(&eid, Action::TextResult, "k2", b"p", t0));
    assert!(
        g2 > g1,
        "a second key takes a larger generation, not 1 again"
    );
    // Re-reserve k1 after its TTL: its new generation is larger than every
    // generation handed out so far, not g1 + 1 computed from the old row.
    let g1b =
        fresh_token(ext.remember_mutation_at_test(&eid, Action::TextResult, "k1", b"p", t0 + ttl));
    assert!(g1b > g2, "a re-reserve draws from the global sequence");
}

// ---- Participant resolution: an ambiguous name is refused ----

#[test]
fn an_ambiguous_participant_name_is_refused_not_the_oldest() {
    // #8: two live participants share a name. Resolving by that name is
    // Ambiguous (never silently the oldest); resolving by id still works.
    let ext = store();
    let (id1, _, _) = approve(&ext, "dup");
    let (id2, _, _) = approve(&ext, "dup");
    assert!(matches!(
        ext.resolve_participant("dup"),
        super::ParticipantResolve::Ambiguous
    ));
    assert!(matches!(
        ext.resolve_participant(&id1),
        super::ParticipantResolve::One(p) if p.id == id1
    ));
    assert!(matches!(
        ext.resolve_participant(&id2),
        super::ParticipantResolve::One(p) if p.id == id2
    ));
    assert!(matches!(
        ext.resolve_participant("nobody"),
        super::ParticipantResolve::None
    ));
    // Revoking one disambiguates: the remaining live one resolves by name.
    assert!(ext.revoke_participant(&id1).unwrap());
    assert!(matches!(
        ext.resolve_participant("dup"),
        super::ParticipantResolve::One(p) if p.id == id2
    ));
}

// ---- Refresh family lifetime and idle caps ----

#[test]
fn a_family_past_its_lifetime_stops_refreshing_and_authenticating() {
    // #5: even refreshed the whole time, a family stops at the max lifetime —
    // a leaked token cannot outlive the cap.
    let ext = store();
    let (id, access0, refresh0) = approve(&ext, "dots");
    assert!(ext.authenticate(Some(&bearer(&access0))).is_some());
    ext.age_created(&id, super::MAX_LIFETIME + 1);
    assert!(
        ext.authenticate(Some(&bearer(&access0))).is_none(),
        "a family past its lifetime no longer authenticates, even mid-token"
    );
    assert!(
        matches!(
            ext.refresh(&refresh0, CLIENT, &KEY),
            super::Refresh::Invalid
        ),
        "and no longer refreshes"
    );
}

#[test]
fn a_family_idle_too_long_stops_refreshing() {
    // #5: a family that has not refreshed within the idle window stops.
    let ext = store();
    let (id, _, refresh0) = approve(&ext, "dots");
    ext.age_tokens(&id, super::IDLE_EXPIRY + 1);
    assert!(matches!(
        ext.refresh(&refresh0, CLIENT, &KEY),
        super::Refresh::Invalid
    ));
}

// ---- Durability ----

#[test]
fn participants_engagements_and_credentials_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("external.sqlite3");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (id, access, engagement_id) = {
        let ext = rt.block_on(External::open(Some(path.clone()))).unwrap();
        let (id, access, _) = approve(&ext, "dots");
        let e = ext
            .open_engagement(
                &id,
                "local",
                "ws",
                "work-1",
                i64::MAX,
                vec![Action::Converse],
                InputLevel::PrivateRepo,
                "owner",
            )
            .unwrap()
            .unwrap();
        (id, access, e.id)
    };
    // Reopen: the credential still authenticates and the engagement is live.
    let ext = rt.block_on(External::open(Some(path))).unwrap();
    let principal = ext
        .authenticate(Some(&bearer(&access)))
        .expect("credential persisted");
    assert_eq!(principal.participant_id, id);
    let e = ext
        .engagement_for(
            &principal,
            &engagement_id,
            Action::Converse,
            "local",
            "ws",
            "work-1",
        )
        .expect("engagement persisted");
    assert_eq!(e.input_level, InputLevel::PrivateRepo);
}

// ---- Expiry: mutation keys and results are swept and budgeted ----

#[test]
fn an_expired_engagements_mutation_keys_are_swept() {
    // #6: expiry alone does not revoke, so without a sweep an expired
    // engagement's result rows would linger. The sweep drops them (in memory
    // here; durably when a store is attached), freeing the budget.
    let ext = store();
    let (id, _, _) = approve(&ext, "dots");
    let eid = engage(&ext, &id);
    let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"));
    assert!(ext
        .record_mutation(&eid, Action::TextResult, "k1", token, "r1")
        .unwrap());
    assert_eq!(ext.engagement_result_bytes(&eid), 2, "'r1' is two bytes");
    // Expire it, then sweep: its keys are gone and the budget is freed.
    ext.expire_engagement(&eid, i64::MAX);
    assert_eq!(ext.sweep_expired_mutations(), 1);
    assert_eq!(ext.engagement_result_bytes(&eid), 0);
    // A live engagement's keys are left alone by the sweep.
    let eid2 = engage(&ext, &id);
    let _ = fresh_token(ext.remember_mutation(&eid2, Action::TextResult, "k", b"p"));
    assert_eq!(ext.sweep_expired_mutations(), 0);
}

#[test]
fn a_result_over_the_engagement_budget_is_refused() {
    // #6: recorded result bytes count against the engagement's storage
    // budget. Past it the result is refused (the reservation stays, so a
    // smaller retry can still record).
    let ext = store();
    let (id, _, _) = approve(&ext, "dots");
    // A tiny budget so one modest result trips it.
    let eid = ext
        .open_engagement(
            &id,
            "local",
            "ws",
            "work-1",
            i64::MAX,
            vec![Action::TextResult],
            InputLevel::Excerpts,
            "owner",
        )
        .unwrap()
        .unwrap()
        .id;
    ext.set_storage_bytes_for_test(&eid, 8);
    let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"));
    assert!(
        ext.record_mutation(&eid, Action::TextResult, "k1", token, "0123456789")
            .is_err(),
        "a result past the budget is refused"
    );
    // The reservation survived: a result within budget records.
    assert!(ext
        .record_mutation(&eid, Action::TextResult, "k1", token, "ok")
        .unwrap());
}

// ---- Startup/periodic sweep purges expired engagements' keys ----

#[test]
fn an_expired_engagements_keys_are_swept_at_reopen() {
    // #6 startup sweep: an engagement that expired while the daemon was down
    // has its keys purged durably at the next open. The engagement is opened
    // already-expired (expires_at in the past, persisted that way); the key is
    // still reservable/recordable (those gate on the reservation, not
    // liveness), so a result exists on disk for the sweep to drop.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("external.sqlite3");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let count_rows = |eid: &str| {
        rusqlite::Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM mutation_keys WHERE engagement_id = ?1",
                [eid],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    let eid = {
        let ext = rt.block_on(External::open(Some(path.clone()))).unwrap();
        let (id, _, _) = approve(&ext, "dots");
        // Open it live so the key can be reserved and recorded (reserving now
        // refuses a dead engagement, #6), then record a result.
        let eid = ext
            .open_engagement(
                &id,
                "local",
                "ws",
                "work-1",
                i64::MAX,
                vec![Action::TextResult],
                InputLevel::Excerpts,
                "owner",
            )
            .unwrap()
            .unwrap()
            .id;
        let token = fresh_token(ext.remember_mutation(&eid, Action::TextResult, "k1", b"p"));
        assert!(ext
            .record_mutation(&eid, Action::TextResult, "k1", token, "r1")
            .unwrap());
        assert_eq!(count_rows(&eid), 1, "the row is on disk before reopen");
        // Mark it expired on disk, as if it had expired while the daemon was
        // down: the startup sweep at the next open must find and purge it.
        drop(ext);
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE engagements SET expires_at = 1 WHERE id = ?1",
                [&eid],
            )
            .unwrap();
        eid
    };
    // Reopen: the startup sweep purges the expired engagement's keys, in
    // memory and durably.
    let ext = rt.block_on(External::open(Some(path.clone()))).unwrap();
    assert_eq!(ext.engagement_result_bytes(&eid), 0);
    assert_eq!(
        count_rows(&eid),
        0,
        "the startup sweep purged the rows durably"
    );
}

#[test]
fn a_voided_family_stays_dead_across_a_reopen() {
    // #4: a replay voids the family durably (a tombstone), so even if the
    // credential row somehow survived, a reopen does not resurrect it.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("external.sqlite3");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (access0, refresh0) = {
        let ext = rt.block_on(External::open(Some(path.clone()))).unwrap();
        let (id, access0, refresh0) = approve(&ext, "dots");
        // Rotate once, then replay the old token past the grace: the family
        // is voided.
        let super::Refresh::Issued { .. } = ext.refresh(&refresh0, CLIENT, &KEY) else {
            panic!("first refresh issues");
        };
        ext.age_tokens(&id, super::tokens::REUSE_GRACE + 1);
        assert!(matches!(
            ext.refresh(&refresh0, CLIENT, &KEY),
            super::Refresh::Reused
        ));
        (access0, refresh0)
    };
    // Reopen: neither the old access token nor any token in the family works.
    let ext = rt.block_on(External::open(Some(path))).unwrap();
    assert!(
        ext.authenticate(Some(&bearer(&access0))).is_none(),
        "a voided family's token is dead after a restart"
    );
    assert!(matches!(
        ext.refresh(&refresh0, CLIENT, &KEY),
        super::Refresh::Invalid | super::Refresh::Reused
    ));
}

// ---- Single-version schema, created in one transaction ----

#[test]
fn an_empty_or_interrupted_first_init_opens_cleanly() {
    // Finding #4: the application id, every table and `user_version` are
    // created in one transaction, so there is no half-made state with the
    // application id stamped but no version. An interrupted first init leaves
    // the file empty (nothing committed); the next open creates it cleanly
    // rather than rejecting it. There is no migration path (this store has
    // never shipped): a database is either empty or already at version 1.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("external.sqlite3");
    // An empty database file, as a crash between create-file and the schema
    // transaction would leave it: no application id, no tables, no version.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let application: i64 = conn
            .query_row("PRAGMA application_id", [], |row| row.get(0))
            .unwrap();
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            (application, tables),
            (0, 0),
            "an empty, uninitialized file"
        );
    }
    // Open at this HEAD: it initializes cleanly and stamps the one version.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let ext = rt
        .block_on(External::open(Some(path.clone())))
        .expect("an empty database initializes and opens");
    // A round-trip still works (it really is a usable store).
    let (_id, access, _) = approve(&ext, "dots");
    assert!(ext.authenticate(Some(&bearer(&access))).is_some());
    drop(ext);
    let conn = rusqlite::Connection::open(&path).unwrap();
    let application: i64 = conn
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(application, 0x4D58_4558, "the application id is stamped");
    assert_eq!(version, 1, "the one and only schema version is stamped");
}

// ---- End-to-end OAuth: approve as external, never as a device ----

mod oauth_e2e {
    use crate::dashboard::external::External;
    use crate::dashboard::server::{router, AppState};
    use crate::dashboard::DashboardConfig;
    use axum::body::{to_bytes, Body};
    use axum::http::{header, Request, StatusCode};
    use axum::Router;
    use base64::Engine as _;
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    use std::time::Duration;
    use tower::ServiceExt;

    const TOKEN: &str = "operator-token";
    const ORIGIN: &str = "https://tend.example";
    const REDIRECT: &str = "https://client.example/callback";
    const VERIFIER: &str = "a-long-enough-pkce-code-verifier-0123456789-abcdefghijkl";

    fn state() -> AppState {
        let mut config = DashboardConfig::loopback_default();
        config.token = Some(TOKEN.into());
        config.remote_mcp_origin = Some(ORIGIN.to_owned());
        AppState::new(
            crate::Store::shared(),
            Arc::new(config),
            Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(
                60,
            ))),
            crate::session::PtySessionBackend::shared(),
        )
    }

    struct Reply {
        status: StatusCode,
        headers: axum::http::HeaderMap,
        text: String,
    }
    impl Reply {
        fn json(&self) -> Value {
            serde_json::from_str(&self.text).unwrap_or(Value::Null)
        }
        fn location(&self) -> url::Url {
            url::Url::parse(self.headers[header::LOCATION].to_str().unwrap()).unwrap()
        }
    }

    async fn send(app: &Router, request: Request<Body>) -> Reply {
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), 1 << 22).await.unwrap();
        Reply {
            status,
            headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }
    async fn get(app: &Router, uri: &str) -> Reply {
        send(app, Request::get(uri).body(Body::empty()).unwrap()).await
    }
    async fn post_json(app: &Router, uri: &str, bearer: Option<&str>, body: &Value) -> Reply {
        let mut request = Request::post(uri).header(header::CONTENT_TYPE, "application/json");
        if let Some(bearer) = bearer {
            request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
        }
        send(app, request.body(Body::from(body.to_string())).unwrap()).await
    }
    async fn token_form(app: &Router, form: &[(&str, &str)]) -> Reply {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        send(
            app,
            Request::post("/oauth/token")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
    }
    fn challenge(verifier: &str) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
    }
    async fn register(app: &Router) -> String {
        register_with(app, &["authorization_code", "refresh_token"]).await
    }
    async fn register_with(app: &Router, grants: &[&str]) -> String {
        let reply = post_json(
            app,
            "/oauth/register",
            None,
            &json!({
                "client_name": "Dots",
                "redirect_uris": [REDIRECT],
                "grant_types": grants,
            }),
        )
        .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text);
        reply.json()["client_id"].as_str().unwrap().to_owned()
    }
    fn authorize_uri(client_id: &str) -> String {
        // No `scope`: the device path would default to Operate. The external
        // path must not — external authority is engagement-scoped.
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("response_type", "code"),
                ("client_id", client_id),
                ("redirect_uri", REDIRECT),
                ("code_challenge", &challenge(VERIFIER)),
                ("code_challenge_method", "S256"),
                ("state", "xyz"),
                ("resource", &format!("{ORIGIN}/mcp")),
            ])
            .finish();
        format!("/oauth/authorize?{query}")
    }
    fn waiting(reply: &Reply) -> (String, String) {
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
        let start = reply.text.find("url=").unwrap() + 4;
        let end = start + reply.text[start..].find('"').unwrap();
        let wait = reply.text[start..end].to_owned();
        let start = reply.text.find("class=\"code\">").unwrap() + 13;
        let code = reply.text[start..start + 9].to_owned();
        (wait, code)
    }

    #[tokio::test]
    async fn approving_as_external_issues_tex_tokens_and_creates_no_device() {
        let st = state();
        let app = router(st.clone());
        let client_id = register(&app).await;
        let (wait, user_code) = waiting(&get(&app, &authorize_uri(&client_id)).await);
        // The lookup tells the operator this request may become external.
        let looked = post_json(
            &app,
            "/api/devices/lookup",
            Some(TOKEN),
            &json!({ "user_code": user_code }),
        )
        .await;
        assert_eq!(looked.status, StatusCode::OK, "{}", looked.text);
        assert_eq!(looked.json()["request"]["external_eligible"], true);
        // The owner approves as an external participant named `dots`.
        let approved = post_json(
            &app,
            "/api/devices/approve",
            Some(TOKEN),
            &json!({
                "user_code": user_code,
                "external": true,
                "external_name": "dots",
                "external_kind": "agent",
            }),
        )
        .await;
        assert_eq!(approved.status, StatusCode::OK, "{}", approved.text);
        assert_eq!(approved.json()["approved"]["principal"], "external");
        // The waiting page redirects back with a code.
        let back = get(&app, &wait).await;
        assert_eq!(back.status, StatusCode::SEE_OTHER, "{}", back.text);
        let code = back
            .location()
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();
        // No device was created: this is an external principal, not a device.
        assert!(
            st.devices.list().is_empty(),
            "an external approval must create no device"
        );
        // #2: no participant exists yet either — it is minted only at code
        // exchange, so an unexchanged code occupies no slot.
        assert!(
            st.external.participants().is_empty(),
            "no participant until the code is exchanged"
        );
        // Exchange the code: a `tex_` access token and a `ter_` refresh
        // token, and NO scope (no Operate default on the external path).
        let tokens = token_form(
            &app,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("code_verifier", VERIFIER),
                ("client_id", &client_id),
                ("redirect_uri", REDIRECT),
            ],
        )
        .await;
        assert_eq!(tokens.status, StatusCode::OK, "{}", tokens.text);
        let body = tokens.json();
        let access = body["access_token"].as_str().unwrap();
        let refresh = body["refresh_token"].as_str().unwrap();
        assert!(access.starts_with("tex_"), "access token is external");
        assert!(refresh.starts_with("ter_"), "refresh token is external");
        assert!(
            body["scope"].is_null(),
            "the external path grants no scope (no Operate default)"
        );
        // The access token authenticates as an external participant...
        let principal = st
            .external
            .authenticate(Some(&format!("Bearer {access}")))
            .expect("external token authenticates");
        assert_eq!(principal.name, "dots");
        // After exchange the participant exists (minted at exchange, #2).
        assert_eq!(st.external.participants().len(), 1);
        // ...and never as a device.
        assert!(
            st.devices
                .authenticate(Some(&format!("Bearer {access}")))
                .is_none(),
            "the external token must not pass the device validator"
        );
        // The refresh token rotates in the external store.
        let rotated = token_form(
            &app,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", &client_id),
            ],
        )
        .await;
        assert_eq!(rotated.status, StatusCode::OK, "{}", rotated.text);
        assert!(rotated.json()["access_token"]
            .as_str()
            .unwrap()
            .starts_with("tex_"));
    }

    /// Drive authorize → approve-as-external → return the code.
    async fn external_code(app: &Router, client_id: &str) -> String {
        let (wait, user_code) = waiting(&get(app, &authorize_uri(client_id)).await);
        let approved = post_json(
            app,
            "/api/devices/approve",
            Some(TOKEN),
            &json!({
                "user_code": user_code, "external": true,
                "external_name": "dots", "external_kind": "agent",
            }),
        )
        .await;
        assert_eq!(approved.status, StatusCode::OK, "{}", approved.text);
        let back = get(app, &wait).await;
        back.location()
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned()
    }

    #[tokio::test]
    async fn an_unexchanged_external_code_leaves_no_participant() {
        // #2: the participant is minted only at exchange. An approved but
        // never-exchanged code occupies no slot — nothing durable was written.
        let st = state();
        let app = router(st.clone());
        let client_id = register(&app).await;
        let _code = external_code(&app, &client_id).await;
        assert!(
            st.external.participants().is_empty(),
            "an unexchanged external code mints no participant"
        );
    }

    #[tokio::test]
    async fn a_transient_store_failure_at_exchange_is_retry_safe() {
        // Finding (Low): a transient store failure while minting the external
        // participant used to consume the code and leave a retry with
        // `invalid_grant`. Now the exchange is retry-safe: it answers
        // `temporarily_unavailable`, keeps the code, and a retry succeeds.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("external.sqlite3");
        let mut st = state();
        // Swap in a durable external store so a write can be made to fail.
        st.external = External::open(Some(path)).await.unwrap();
        let app = router(st.clone());
        let client_id = register(&app).await;
        let code = external_code(&app, &client_id).await;
        // The first (and only pending) durable write — the participant +
        // credential insert — fails.
        st.external.fail_next_writes_for_test(1);
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("code_verifier", VERIFIER),
            ("client_id", client_id.as_str()),
            ("redirect_uri", REDIRECT),
        ];
        let first = token_form(&app, &form).await;
        assert_eq!(
            first.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "a transient failure is temporarily_unavailable, not invalid_grant: {}",
            first.text
        );
        assert_eq!(first.json()["error"], "temporarily_unavailable");
        assert!(
            st.external.participants().is_empty(),
            "nothing durable was written"
        );
        // The retry with the same code now succeeds: the code was not consumed.
        let second = token_form(&app, &form).await;
        assert_eq!(second.status, StatusCode::OK, "{}", second.text);
        assert!(second.json()["access_token"]
            .as_str()
            .unwrap()
            .starts_with("tex_"));
        assert_eq!(st.external.participants().len(), 1);
    }

    #[tokio::test]
    async fn an_authcode_only_client_gets_no_external_refresh_token() {
        // #9: a client registered only for authorization_code must not be
        // handed a refresh token it could never use at the refresh endpoint.
        let st = state();
        let app = router(st.clone());
        let client_id = register_with(&app, &["authorization_code"]).await;
        let code = external_code(&app, &client_id).await;
        let tokens = token_form(
            &app,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("code_verifier", VERIFIER),
                ("client_id", &client_id),
                ("redirect_uri", REDIRECT),
            ],
        )
        .await;
        assert_eq!(tokens.status, StatusCode::OK, "{}", tokens.text);
        let body = tokens.json();
        assert!(
            body["access_token"].as_str().unwrap().starts_with("tex_"),
            "still issues the access token"
        );
        assert!(
            body.get("refresh_token").is_none() || body["refresh_token"].is_null(),
            "no refresh token for an authorization_code-only client"
        );
    }

    #[tokio::test]
    async fn approving_as_a_device_still_issues_a_device_token() {
        // The default (no external flag) is unchanged: a device token.
        let st = state();
        let app = router(st.clone());
        let client_id = register(&app).await;
        let (wait, user_code) = waiting(&get(&app, &authorize_uri(&client_id)).await);
        post_json(
            &app,
            "/api/devices/approve",
            Some(TOKEN),
            &json!({ "user_code": user_code, "scope": "decide" }),
        )
        .await;
        let back = get(&app, &wait).await;
        let code = back
            .location()
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();
        let tokens = token_form(
            &app,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("code_verifier", VERIFIER),
                ("client_id", &client_id),
                ("redirect_uri", REDIRECT),
            ],
        )
        .await;
        let access = tokens.json()["access_token"].as_str().unwrap().to_owned();
        assert!(access.starts_with("tdv_"), "a device gets a device token");
        assert_eq!(st.devices.list().len(), 1);
        assert!(st.external.participants().is_empty());
    }
}

#[test]
fn a_device_link_survives_a_restart_and_an_older_store_gains_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("external.sqlite3");
    let rt = tokio::runtime::Runtime::new().unwrap();
    {
        // A store written before device links existed: no `device_links` table.
        let ext = rt.block_on(External::open(Some(path.clone()))).unwrap();
        approve(&ext, "dots");
        drop(ext);
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute("DROP TABLE device_links", [])
            .unwrap();
    }
    let linked = {
        let ext = rt.block_on(External::open(Some(path.clone()))).unwrap();
        let participant = ext
            .link_device("muse", ParticipantKind::Agent, "dev_1")
            .unwrap()
            .unwrap();
        assert_eq!(participant.device.as_deref(), Some("dev_1"));
        assert!(matches!(
            ext.link_device("muse2", ParticipantKind::Agent, "dev_1")
                .unwrap(),
            Err(super::LinkRefusal::AlreadyLinked)
        ));
        participant.id
    };
    let reopened = rt.block_on(External::open(Some(path))).unwrap();
    let principal = reopened
        .principal_for_device("dev_1")
        .expect("still linked");
    assert_eq!(principal.participant_id, linked);
    assert_eq!(principal.name, "muse");
    assert!(reopened.principal_for_device("dev_2").is_none());
    // The approved (credentialed) participant is not linked to any device.
    assert_eq!(
        reopened
            .participants()
            .iter()
            .filter(|p| p.device.is_some())
            .count(),
        1
    );
    // A revoked link no longer names a principal.
    reopened.revoke_participant(&linked).unwrap();
    assert!(reopened.principal_for_device("dev_1").is_none());
}

/// A stored action or input level this build cannot read (a newer build
/// wrote it) is reported on reload, never dropped or folded into a denial:
/// an action missing from the readable set is `Unreadable`, not
/// `ActionNotAllowed`.
#[test]
fn an_unreadable_stored_authority_is_no_denial() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("external.sqlite3");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (engagement_id, access) = {
        let ext = rt.block_on(External::open(Some(path.clone()))).unwrap();
        let (id, access, _) = approve(&ext, "dots");
        let engagement = ext
            .open_engagement(
                &id,
                "local",
                "ws",
                "work-1",
                i64::MAX,
                vec![Action::Converse, Action::TextResult],
                InputLevel::Excerpts,
                "owner",
            )
            .unwrap()
            .unwrap();
        drop(ext);
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE engagements SET actions = 'converse,future_action', \
                 input_level = 'future_level' WHERE id = ?1",
                [&engagement.id],
            )
            .unwrap();
        (engagement.id, access)
    };
    let reopened = rt.block_on(External::open(Some(path))).unwrap();
    let engagement = reopened
        .engagements()
        .into_iter()
        .find(|e| e.id == engagement_id)
        .unwrap();
    assert_eq!(engagement.actions, vec![Action::Converse]);
    assert!(engagement.actions_unreadable);
    assert!(engagement.input_level_unreadable);
    let principal = reopened.authenticate(Some(&bearer(&access))).unwrap();
    let gate =
        |op| reopened.engagement_for(&principal, &engagement_id, op, "local", "ws", "work-1");
    assert!(gate(Action::Converse).is_ok());
    assert_eq!(
        gate(Action::TextResult).unwrap_err(),
        super::EngagementError::Unreadable
    );
}
