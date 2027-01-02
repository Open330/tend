//! The owner's standing text setting: what it lets go without asking, that
//! every doubt asks, who may turn it on, how it ends, and that nothing gives
//! a send back to its 24-hour count.
use super::super::store::{Charge, Row, Store, MAX_DAILY, MAX_DAYS};
use super::super::unread::{Cleared, Fixed, PrivateNames, SignedInOwner};
use super::super::SendFailure;
use super::*;
use crate::dashboard::operator::{LoginConfig, Via};

const DAY: i64 = 24 * 60 * 60;
const ACCOUNT: &str = "alice";

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

/// A text-only assignment: no inputs, no basis revision.
fn text(objective: &str) -> Payload {
    Payload::Assignment {
        objective: objective.into(),
        acceptance_criteria: vec!["Answers it".into()],
        basis_revision: None,
        inputs: vec![],
        brief: None,
    }
}

/// The relay, looking for names this test chose rather than this machine's.
fn relay(env: &Env, names: Option<&[&str]>) -> Relay {
    let mut relay = env.relay();
    relay.private_names = PrivateNames::default();
    relay.private_names.fixed =
        Some(Fixed(names.map(|names| {
            names.iter().map(|name| (*name).to_owned()).collect()
        })));
    relay
}

async fn ask(env: &Env, engagement: &Engagement, payload: Payload) -> Value {
    ask_as(env, engagement, payload, None).await
}

async fn ask_as(
    env: &Env,
    engagement: &Engagement,
    payload: Payload,
    dispatch: Option<String>,
) -> Value {
    relay(env, Some(&[ACCOUNT, "alice-mini"]))
        .propose(&agent(None), engagement, "dots", payload, dispatch)
        .await
        .unwrap()
}

fn row(env: &Env, receipt: &Value) -> Row {
    env.state
        .outbound
        .get(receipt["outbound_id"].as_str().unwrap())
        .unwrap()
        .unwrap()
}

/// The owner approves `receipt`'s card on the dashboard and the sweep carries
/// it out.
async fn approve(env: &Env, receipt: &Value) {
    let id = receipt["approval_request_id"].as_str().unwrap();
    let (status, reply) = env
        .post(
            &format!("/api/decisions/requests/{id}"),
            TOKEN,
            &json!({"answer": "", "approval": "approved"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    env.relay().process_approvals().await;
    assert_eq!(row(env, receipt).state, State::Sent);
}

/// The participant finishes `receipt`'s request, freeing its budget slot.
async fn finish(env: &Env, token: &str, receipt: &Value) {
    let id = row(env, receipt).request_id.unwrap();
    let (view, _) = env
        .tool(token, "ext_get_assignment", json!({"id": id}))
        .await;
    let attempt = view["attempt"]["id"].as_str().unwrap().to_owned();
    env.tool(
        token,
        "ext_claim",
        json!({"id": id, "key": format!("c-{id}")}),
    )
    .await;
    let (view, _) = env
        .tool(token, "ext_get_assignment", json!({"id": id}))
        .await;
    let mut report =
        json!({"attempt_id": attempt, "criteria": [{"criterion": 0, "outcome": "fail"}]});
    if !view["attempt"]["basis_revision"].is_null() {
        report["basis_revision"] = view["attempt"]["basis_revision"].clone();
    }
    let (submitted, is_error) = env
        .tool(
            token,
            "ext_submit",
            json!({
                "id": id, "attempt": attempt, "key": format!("s-{id}"), "status": "failed",
                "generation": view["generation"], "summary": "Done",
                "report": report,
            }),
        )
        .await;
    assert!(!is_error, "{submitted}");
}

/// Turn the setting on for `participant` as the signed-in owner would.
pub(super) fn turn_on(env: &Env, participant: &str, daily_limit: u32) {
    env.state
        .outbound
        .set_standing(
            &SignedInOwner::for_test(),
            participant,
            MAX_DAYS,
            daily_limit,
            now(),
        )
        .unwrap();
}

/// Let the setting run out: it was set two days ago for one day.
fn run_out(env: &Env) {
    env.state.outbound.execute_for_test(&format!(
        "UPDATE standing_text SET updated_at = {0} - 2 * 86400, expires_at = {0} - 86400",
        now()
    ));
}

/// The approved and finished first send of a new engagement on `work`.
async fn opened(env: &Env, participant: &str, token: &str, work: &str) -> Engagement {
    let engagement = env.engage(participant, "local", work, InputLevel::Excerpts);
    let first = ask(env, &engagement, text("First question")).await;
    assert_eq!(first["state"], "awaiting_approval", "{first}");
    approve(env, &first).await;
    finish(env, token, &first).await;
    engagement
}

/// An engagement past its first send, whose participant has the setting on
/// with `daily_limit`.
async fn standing(env: &Env, daily_limit: u32) -> (Engagement, String) {
    let (pid, token) = env.participant("dots");
    turn_on(env, &pid, daily_limit);
    let engagement = opened(env, &pid, &token, WORK).await;
    assert_eq!(used(env, &pid), 0, "an approved send is not charged");
    (engagement, token)
}

fn used(env: &Env, participant: &str) -> u32 {
    env.state
        .outbound
        .standing(participant, now())
        .unwrap()
        .map_or(0, |standing| standing.used_24h)
}

fn charges(store: &Store) -> i64 {
    store.count_for_test("SELECT COUNT(*) FROM standing_text_charges")
}

/// How many requests the participant's feed says were sent to it.
async fn dispatched(env: &Env, engagement: &Engagement) -> usize {
    env.state
        .collaboration
        .external_events(&super::super::endpoint(engagement), 0, 100)
        .await
        .unwrap()
        .events
        .iter()
        .filter(|event| event.kind == crate::collaboration::external::ExternalEventKind::Dispatched)
        .count()
}

fn stored(id: &str, dispatch_id: Option<&str>) -> Row {
    Row {
        id: id.into(),
        engagement_id: "e1".into(),
        participant_id: "p1".into(),
        participant_name: "dots".into(),
        proposer: serde_json::to_string(&relay_console()).unwrap(),
        workspace_id: WS.into(),
        work_id: WORK.into(),
        payload: text("Stored"),
        state: State::AwaitingApproval,
        approval_request_id: None,
        request_id: None,
        note: None,
        created_at: 1,
        updated_at: 1,
        dispatch_id: dispatch_id.map(Into::into),
        approval_reason: None,
        card_body: None,
    }
}

/// Charge a new row to participant `p1` at `at`: whether it may go.
fn charge(store: &Store, id: &str, at: i64) -> bool {
    let row = stored(id, None);
    store
        .insert_charged(&row, &Cleared::for_test(&row.payload), at, || true)
        .unwrap()
        .is_some()
}

/// [`charge`], and delivered in the same second.
fn sent(store: &Store, id: &str, at: i64) -> bool {
    charge(store, id, at)
        && store
            .transition(id, State::AwaitingApproval, State::Sending, None, None, at)
            .unwrap()
        && store
            .confirm_dispatch(id, "r", "e1", None, "hash", at)
            .unwrap()
}

fn set(store: &Store, days: u32, daily_limit: u32, at: i64) {
    store
        .set_standing(&SignedInOwner::for_test(), "p1", days, daily_limit, at)
        .unwrap();
}

/// A row charged on `engagement` whose process stopped right after, or, with
/// `on_its_way`, after it was marked on its way and before the mailbox had it.
fn held(env: &Env, engagement: &Engagement, on_its_way: bool) -> Row {
    let row = Row {
        id: format!("xo_{}", uuid::Uuid::new_v4().simple()),
        engagement_id: engagement.id.clone(),
        participant_id: engagement.participant_id.clone(),
        work_id: engagement.work_id.clone(),
        ..stored("", None)
    };
    env.state
        .outbound
        .insert_charged(&row, &Cleared::for_test(&row.payload), now(), || true)
        .unwrap()
        .expect("charged");
    if on_its_way {
        mark_dispatching(env, &row.id);
    }
    env.state.outbound.get(&row.id).unwrap().unwrap()
}

async fn sweep(env: &Env) {
    for _ in 0..3 {
        env.relay().process_approvals().await;
    }
}

fn card_of(env: &Env, id: &str) -> Value {
    let row = env.state.outbound.get(id).unwrap().unwrap();
    assert_eq!(row.state, State::AwaitingApproval, "{row:?}");
    assert_eq!((&row.request_id, &row.note), (&None, &None), "{row:?}");
    json!({
        "outbound_id": id,
        "approval_request_id": row.approval_request_id.expect("a card asks the owner"),
    })
}

// ---- What it covers ----

#[tokio::test]
async fn it_is_off_until_the_owner_turns_it_on() {
    let env = env().await;
    let (pid, token) = env.participant("dots");
    let engagement = opened(&env, &pid, &token, WORK).await;
    assert_eq!(env.state.outbound.standing(&pid, now()).unwrap(), None);
    let next = ask(&env, &engagement, text("Second question")).await;
    assert_eq!(next["state"], "awaiting_approval", "{next}");
    let reason = row(&env, &next).approval_reason.unwrap();
    assert_eq!(
        reason,
        super::super::TEXT_CHANGED,
        "its card is the old one"
    );
    assert_eq!(charges(&env.state.outbound), 0);
}

#[tokio::test]
async fn texts_go_up_to_the_limit_and_the_next_one_asks() {
    let env = env().await;
    let (engagement, token) = standing(&env, 2).await;
    for n in 1..=2 {
        let sent = ask(&env, &engagement, text(&format!("Question {n}"))).await;
        assert_eq!(sent["state"], "sent", "{sent}");
        assert_eq!(used(&env, &engagement.participant_id), n);
        let (_, listed) = env.get("/api/external/outbound", TOKEN).await;
        let listed = listed["outbound"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == sent["outbound_id"])
            .unwrap()
            .clone();
        assert_eq!(listed["unasked"], true);
        assert_eq!(listed["ask_findings"], json!([]));
        finish(&env, &token, &sent).await;
    }
    let asked = ask(&env, &engagement, text("One too many")).await;
    assert_eq!(asked["state"], "awaiting_approval", "{asked}");
    approve(&env, &asked).await;
    assert_eq!(used(&env, &engagement.participant_id), 2);
    assert_eq!(charges(&env.state.outbound), 2);
}

/// The setting is the participant's: two engagements share one count, and
/// the first send of each asks all the same.
#[tokio::test]
async fn two_engagements_share_one_count_and_each_first_send_asks() {
    let env = env().await;
    let (one, token) = standing(&env, 2).await;
    let two = opened(&env, &one.participant_id, &token, "work-2").await;
    for engagement in [&one, &two] {
        let sent = ask(&env, engagement, text("Next question")).await;
        assert_eq!(sent["state"], "sent", "{sent}");
        finish(&env, &token, &sent).await;
    }
    assert_eq!(used(&env, &one.participant_id), 2);
    for engagement in [&one, &two] {
        let asked = ask(&env, engagement, text("Past the limit")).await;
        assert_eq!(asked["state"], "awaiting_approval", "{asked}");
    }
    // Another participant's setting is its own.
    let (other, _) = env.participant("muse");
    turn_on(&env, &other, 1);
    assert_eq!(used(&env, &other), 0);
}

#[tokio::test]
async fn inputs_basis_and_answers_always_ask() {
    let env = env().await;
    let (engagement, token) = standing(&env, 25).await;
    let with = |inputs: Vec<Input>, basis: Option<&str>| Payload::Assignment {
        objective: "Look at this".into(),
        acceptance_criteria: vec!["Answers it".into()],
        basis_revision: basis.map(Into::into),
        inputs,
        brief: None,
    };
    let repo = Input::Repo {
        url: "https://example.test/repo".into(),
    };
    let excerpt = Input::Excerpt {
        path: "a.txt".into(),
        lines: None,
        text: "x".into(),
    };
    for payload in [
        with(vec![repo], None),
        with(vec![excerpt], None),
        with(vec![], Some("0123456789abcdef0123456789abcdef01234567")),
    ] {
        // Nor does the one place that skips the owner take it.
        let direct = Row {
            payload: payload.clone(),
            participant_id: engagement.participant_id.clone(),
            engagement_id: engagement.id.clone(),
            ..stored("xo_direct", None)
        };
        let cleared = Cleared::for_test(&payload);
        assert!(env
            .state
            .outbound
            .insert_charged(&direct, &cleared, now(), || true)
            .unwrap()
            .is_none());
        // Approved and delivered, the very same request asks again, once per
        // proposal: a retry reuses its row and card.
        for _ in 0..2 {
            let dispatch = Some(uuid::Uuid::new_v4().to_string());
            let asked = ask_as(&env, &engagement, payload.clone(), dispatch.clone()).await;
            assert_eq!(asked["state"], "awaiting_approval", "{asked}");
            let again = ask_as(&env, &engagement, payload.clone(), dispatch.clone()).await;
            assert_eq!(again["outbound_id"], asked["outbound_id"]);
            assert_eq!(again["approval_request_id"], asked["approval_request_id"]);
            approve(&env, &asked).await;
            let after = ask_as(&env, &engagement, payload.clone(), dispatch).await;
            assert_eq!(after["outbound_id"], asked["outbound_id"]);
            assert_eq!(after["state"], "sent", "{after}");
            finish(&env, &token, &asked).await;
        }
    }
    // A reply to the participant's question.
    let sent = ask(&env, &engagement, text("Second question")).await;
    let id = row(&env, &sent).request_id.unwrap();
    let (view, _) = env
        .tool(&token, "ext_get_assignment", json!({"id": id}))
        .await;
    env.tool(&token, "ext_claim", json!({"id": id, "key": "c"}))
        .await;
    env.tool(
        &token,
        "ext_update",
        json!({"id": id, "attempt": view["attempt"]["id"], "generation": 0, "key": "q", "body": "which one?", "question": true}),
    )
    .await;
    let answers_seq = env
        .state
        .collaboration
        .peek_for(&relay_console(), &id)
        .await
        .unwrap()
        .updates
        .iter()
        .rev()
        .find(|u| u.question)
        .map(|u| u.sequence)
        .unwrap();
    let answer = Payload::Answer {
        request_id: id,
        body: "the first".into(),
        answers_seq,
    };
    let answer = ask(&env, &engagement, answer).await;
    assert_eq!(answer["state"], "awaiting_approval", "{answer}");
    assert_eq!(charges(&env.state.outbound), 1);
}

/// Everything the participant sees of a text-only assignment is either what
/// [`super::super::unread`] checks or Tend's own ids and states. A field added
/// to the view fails here until it is put on one side.
#[tokio::test]
async fn the_participant_sees_only_checked_text_and_tends_own_ids() {
    let env = env().await;
    let (engagement, token) = standing(&env, 5).await;
    let mut payload = text("Which is simpler?");
    if let Payload::Assignment { brief, .. } = &mut payload {
        *brief = Some("Two designs.".into());
    }
    let sent = ask(&env, &engagement, payload).await;
    assert_eq!(sent["state"], "sent", "{sent}");
    let id = row(&env, &sent).request_id.unwrap();
    let (view, _) = env
        .tool(&token, "ext_get_assignment", json!({"id": id}))
        .await;
    let mut keys: Vec<&str> = view
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "acceptance_criteria",
            "attempt",
            "basis_revision",
            "brief",
            "engagement",
            "generation",
            "id",
            "inputs",
            "objective",
            "status",
            "thread",
            "type"
        ]
    );
    assert_eq!(view["inputs"], json!([]));
    assert_eq!(view["thread"], json!([]));
    assert_eq!(view["basis_revision"], Value::Null);
    let (events, _) = env.tool(&token, "ext_events", json!({})).await;
    assert!(!events.to_string().contains("Two designs"), "{events}");
    assert!(!view.to_string().contains(WORK), "{view}");
}

// ---- The text check ----

#[tokio::test]
async fn what_the_check_finds_asks_and_only_the_card_shows_it() {
    let env = env().await;
    let (engagement, _) = standing(&env, 5).await;
    for (objective, names, values, hidden) in [
        (
            "Is password: hunter2 a good one?",
            Some(&[ACCOUNT][..]),
            json!(["secret"]),
            "hunter2",
        ),
        (
            "Why does alice see this?",
            Some(&[ACCOUNT][..]),
            json!(["private_name"]),
            ACCOUNT,
        ),
        (
            "A plain question",
            None,
            json!(["check_failed"]),
            "plain question",
        ),
        (
            "A plain question",
            Some(&[][..]),
            json!(["check_failed"]),
            "plain question",
        ),
    ] {
        let asked = relay(&env, names)
            .propose(&agent(None), &engagement, "dots", text(objective), None)
            .await
            .unwrap();
        assert_eq!(asked["state"], "awaiting_approval", "{asked}");
        let stored = row(&env, &asked);
        let reason = stored.approval_reason.clone().unwrap();
        assert!(!reason.contains(hidden), "{reason}");
        assert!(reason.starts_with(super::super::TEXT_CHANGED), "{reason}");
        assert!(reason.len() > super::super::TEXT_CHANGED.len(), "{reason}");
        // The card has the whole text: the owner sees what would be sent.
        let card = stored.card_body.unwrap();
        assert!(card.contains(&reason) && card.contains(objective), "{card}");
        let (_, listed) = env.get("/api/external/outbound", TOKEN).await;
        let listed = listed["outbound"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == asked["outbound_id"])
            .unwrap()
            .clone();
        assert_eq!(listed["ask_findings"], values, "{objective}");
        assert_eq!(listed.get("unasked"), None);
        let card = asked["approval_request_id"].as_str().unwrap();
        env.decide(card, ApprovalDecision::Declined).await;
    }
    assert_eq!(charges(&env.state.outbound), 0);
}

/// The check's word on one text does not carry another past the owner.
#[test]
fn a_charge_needs_the_checks_word_on_that_very_text() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("outbound.sqlite3")).unwrap();
    set(&store, 1, 5, 1000);
    let row = stored("xo_1", None);
    let other = Cleared::for_test(&text("Another"));
    assert!(store
        .insert_charged(&row, &other, 1000, || true)
        .unwrap()
        .is_none());
    let own = Cleared::for_test(&row.payload);
    // Nor does a participant or engagement that is no longer live.
    assert!(store
        .insert_charged(&row, &own, 1000, || false)
        .unwrap()
        .is_none());
    assert_eq!(store.count_for_test("SELECT COUNT(*) FROM outbound"), 0);
    assert_eq!(charges(&store), 0);
}

// ---- Who may turn it on ----

const PUBLIC: &str = "https://dash.example.com";

/// An [`Env`] whose dashboard has browser sign-in.
async fn signed_in_env() -> Env {
    let base = env().await;
    let mut config = (*base.state.config).clone();
    config.login = Some(LoginConfig {
        public_url: PUBLIC.into(),
        issuer_url: "https://issuer.example.com".into(),
        client_id: "tend".into(),
        owner_subject: None,
        client_secret_env: None,
        required_group: Some("operator".into()),
        groups_claim: None,
        scopes: vec!["groups".into()],
        enrollment: None,
        viewer_group: Some("viewers".into()),
        viewer_rules: Vec::new(),
    });
    let mut state = AppState::new(
        crate::Store::shared(),
        Arc::new(config),
        Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(
            60,
        ))),
        crate::session::PtySessionBackend::shared(),
    )
    .with_collaboration(CollaborationStore::in_memory(CollaborationOptions {
        enabled: true,
        ..CollaborationOptions::default()
    }))
    .with_proof_node("node-local");
    state.external = base.external.clone();
    Env {
        app: router(state.clone()),
        state,
        ..base
    }
}

/// A request with these headers, and nothing else to say who sent it.
async fn call(
    env: &Env,
    method: &str,
    uri: &str,
    headers: &[(&str, String)],
    body: &Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = env
        .app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 22).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn browser(env: &Env, via: Via) -> Vec<(&'static str, String)> {
    vec![
        ("cookie", env.state.operator.test_session_cookie(via)),
        ("origin", PUBLIC.to_owned()),
        ("x-tend-operator", "1".to_owned()),
    ]
}

fn token_header() -> (&'static str, String) {
    ("authorization", format!("Bearer {TOKEN}"))
}

#[tokio::test]
async fn only_a_signed_in_owner_turns_it_on() {
    let env = signed_in_env().await;
    let (pid, external_token) = env.participant("dots");
    let device = device_token(&env).await;
    let path = format!("/api/external/participants/{pid}/standing-text");
    let body = json!({"days": 7, "daily_limit": 10});
    let bearer = |token: &str| vec![("authorization", format!("Bearer {token}"))];
    let without = |name: &str| -> Vec<_> {
        browser(&env, Via::Group)
            .into_iter()
            .filter(|(header, _)| *header != name)
            .collect()
    };
    let mut foreign = without("origin");
    foreign.push(("origin", "https://evil.example.com".to_owned()));
    let mut token_and_cookie = browser(&env, Via::Group);
    token_and_cookie.push(token_header());
    let mut device_and_cookie = browser(&env, Via::Group);
    device_and_cookie.push(("authorization", format!("Bearer {device}")));
    for (who, headers) in [
        ("nobody", vec![]),
        ("the dashboard token", bearer(TOKEN)),
        ("the token beside a session", token_and_cookie),
        ("a wrong token", bearer("nope")),
        ("a paired device", bearer(&device)),
        ("a paired device beside a session", device_and_cookie),
        ("the participant", bearer(&external_token)),
        ("a viewer", browser(&env, Via::ViewerGroup)),
        (
            "a session without the page's header",
            without("x-tend-operator"),
        ),
        ("a session from another site", foreign),
    ] {
        let (status, reply) = call(&env, "POST", &path, &headers, &body).await;
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED,
            "{who}: {status} {reply}"
        );
        assert_eq!(
            env.state.outbound.standing(&pid, now()).unwrap(),
            None,
            "{who}"
        );
    }
    let (status, _) = call(&env, "POST", &path, &bearer(TOKEN), &body).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let owner = browser(&env, Via::Group);
    let (status, reply) = call(&env, "POST", &path, &owner, &body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let set = &reply["standing_text"];
    assert_eq!(
        (&set["enabled"], &set["daily_limit"], &set["used_24h"]),
        (&json!(true), &json!(10), &json!(0))
    );
    let expires = time::OffsetDateTime::parse(
        set["expires_at"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap()
    .unix_timestamp();
    assert!((expires - now() - 7 * DAY).abs() < 60, "{expires}");

    // Raising or extending it takes the same.
    let more = json!({"days": 30, "daily_limit": 25});
    // (A device does not get as far as the route.)
    for (headers, refused) in [
        (bearer(TOKEN), StatusCode::FORBIDDEN),
        (bearer(&device), StatusCode::UNAUTHORIZED),
    ] {
        let (status, _) = call(&env, "POST", &path, &headers, &more).await;
        assert_eq!(status, refused);
    }
    let kept = env.state.outbound.standing(&pid, now()).unwrap().unwrap();
    assert_eq!((kept.daily_limit, kept.expires_at), (10, expires));
}

#[tokio::test]
async fn a_bad_setting_an_unknown_participant_and_a_broken_store_change_nothing() {
    let env = signed_in_env().await;
    let (pid, _) = env.participant("dots");
    let path = format!("/api/external/participants/{pid}/standing-text");
    let owner = browser(&env, Via::Group);
    for body in [
        json!({"days": 0, "daily_limit": 1}),
        json!({"days": 31, "daily_limit": 1}),
        json!({"days": 1, "daily_limit": 0}),
        json!({"days": 1, "daily_limit": 26}),
        json!({"days": -1, "daily_limit": 1}),
        json!({"days": 1.5, "daily_limit": 1}),
        json!({"days": 1}),
        json!({"daily_limit": 1}),
        json!({"days": 1, "daily_limit": 1, "attested": true}),
        json!([]),
    ] {
        let (status, reply) = call(&env, "POST", &path, &owner, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {reply}");
    }
    let store = &env.state.outbound;
    assert_eq!(
        store.count_for_test("SELECT COUNT(*) FROM standing_text"),
        0
    );
    let good = json!({"days": 1, "daily_limit": 1});
    let unknown = "/api/external/participants/nobody/standing-text";
    let (status, _) = call(&env, "POST", unknown, &owner, &good).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for (days, daily) in [(1, 1), (30, 25)] {
        let body = json!({"days": days, "daily_limit": daily});
        let (status, reply) = call(&env, "POST", &path, &owner, &body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }
    store.execute_for_test(
        "CREATE TRIGGER no_set BEFORE UPDATE ON standing_text \
         BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    );
    let (status, reply) = call(&env, "POST", &path, &owner, &good).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
    let kept = store.standing(&pid, now()).unwrap().unwrap();
    assert_eq!(kept.daily_limit, 25);
    let end = format!("/api/external/participants/{pid}/end-standing-text");
    let (status, _) = call(&env, "POST", &end, &owner, &json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(store.standing(&pid, now()).unwrap().unwrap().enabled);
}

/// A device's decision that its hub attested is an approval of one card, and
/// nothing of it reaches the setting.
#[tokio::test]
async fn an_attested_approval_turns_nothing_on() {
    let env = env().await;
    let (pid, _) = env.participant("dots");
    let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let first = ask(&env, &engagement, text("First question")).await;
    let card = first["approval_request_id"].as_str().unwrap();
    let stamp = serde_json::from_value(json!({
        "op": "approval", "request_id": card, "attestation_id": "a1",
        "hub_node": uuid::Uuid::new_v4(), "hub_label": "hub", "device_id": "d1",
        "device_label": "phone", "owner": "owner", "verified_at": "2026-01-01T00:00:00Z",
    }))
    .unwrap();
    env.state
        .collaboration
        .reply_with_operator_approval(
            &relay_console(),
            card,
            "Recorded.".into(),
            OperatorApproval {
                decision: ApprovalDecision::Approved,
                recorded_by: "phone".into(),
                credential: ApprovalCredential::PairedDevice,
                attested: Some(Box::new(stamp)),
            },
        )
        .await
        .unwrap();
    sweep(&env).await;
    assert_eq!(dispatched(&env, &engagement).await, 0);
    assert_eq!(env.state.outbound.standing(&pid, now()).unwrap(), None);
}

/// tendd's socket, every MCP tool and the CLI have no way in: the setter
/// takes a [`SignedInOwner`], one route makes one, and no tool names it.
#[tokio::test]
async fn no_socket_request_tool_or_command_turns_it_on() {
    fn sources(dir: &std::path::Path, into: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, into);
            } else if path.extension().is_some_and(|e| e == "rs") {
                into.push(path);
            }
        }
    }
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates).unwrap() {
        let source = entry.unwrap().path().join("src");
        if source.is_dir() {
            sources(&source, &mut files);
        }
    }
    let naming = |needle: &str| -> Vec<String> {
        let mut found: Vec<String> = files
            .iter()
            .filter(|path| std::fs::read_to_string(path).unwrap().contains(needle))
            .map(|path| {
                path.strip_prefix(crates)
                    .unwrap()
                    .display()
                    .to_string()
                    .replace('\\', "/")
            })
            .filter(|path| !path.ends_with("/tests.rs") && !path.ends_with("tests/standing.rs"))
            .collect();
        found.sort();
        found
    };
    let routes = "tend/src/dashboard/external/routes.rs";
    assert_eq!(naming("SignedInOwner::of("), [routes]);
    assert_eq!(naming(".set_standing("), [routes]);
    // Tend for Windows names it only to refuse to forward it.
    let tray = "tend-app/src/proxy.rs";
    assert_eq!(naming("/standing-text"), [tray, routes]);
    assert_eq!(naming("set_standing_text"), [routes]);
    let unread = "tend/src/dashboard/external_work/unread.rs";
    assert_eq!(naming("struct SignedInOwner"), [unread]);

    let env = env().await;
    let (pid, token) = env.participant("dots");
    let device = device_token(&env).await;
    for caller in [&token, &device] {
        for name in env.tool_names(caller).await {
            assert!(!name.contains("standing"), "{name}");
        }
        for name in [
            "set_standing_text",
            "ext_set_standing_text",
            "end_standing_text",
        ] {
            let arguments = json!({"id": pid, "days": 1, "daily_limit": 1});
            let (error, is_error) = env.tool(caller, name, arguments).await;
            assert!(is_error, "{error}");
            assert_eq!(error["message"], "unknown tool");
        }
    }
    assert_eq!(env.state.outbound.standing(&pid, now()).unwrap(), None);
}

#[tokio::test]
async fn the_list_shows_the_setting_and_says_when_it_cannot_be_read() {
    let env = signed_in_env().await;
    let (on, _) = env.participant("dots");
    let (off, _) = env.participant("muse");
    turn_on(&env, &on, 3);
    let list = "/api/external/participants";
    let shown = |reply: &Value, id: &str| {
        reply["participants"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()["standing_text"]
            .clone()
    };
    let owner = browser(&env, Via::Group);
    let (_, reply) = call(&env, "GET", list, &owner, &json!({})).await;
    assert_eq!(reply["can_enable_standing_text"], true, "{reply}");
    assert_eq!(reply["standing_text_unavailable"], false);
    assert_eq!(shown(&reply, &on)["daily_limit"], 3);
    assert_eq!(shown(&reply, &off), Value::Null);
    let (_, reply) = call(&env, "GET", list, &[token_header()], &json!({})).await;
    assert_eq!(reply["can_enable_standing_text"], false, "{reply}");

    // Past its time it stays listed, and is no longer on.
    run_out(&env);
    let (_, reply) = env.get(list, TOKEN).await;
    assert_eq!(shown(&reply, &on)["enabled"], false);
    assert_eq!(shown(&reply, &on)["daily_limit"], 3);

    // A paired device reads none of it.
    let device = device_token(&env).await;
    let (status, reply) = env.get(list, &device).await;
    assert!(!status.is_success(), "{reply}");

    env.state
        .outbound
        .execute_for_test("UPDATE standing_text SET expires_at = 'soon'");
    let (status, reply) = env.get(list, TOKEN).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["standing_text_unavailable"], true, "{reply}");
    assert_eq!(shown(&reply, &on), Value::Null);
}

// ---- The count ----

#[test]
fn the_sql_limits_are_the_constants() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("outbound.sqlite3")).unwrap();
    let on = |days: i64, limit: i64| {
        store.execute_for_test(&format!(
            "INSERT OR REPLACE INTO standing_text VALUES \
             ('p1', 'g', 1, {limit}, 1000 + {days} * 86400, 1000)"
        ));
        store.standing_in_force("p1", 1000).unwrap()
    };
    let (days, daily) = (i64::from(MAX_DAYS), i64::from(MAX_DAILY));
    assert!(on(days, daily));
    assert!(!on(days + 1, daily));
    assert!(!on(days, daily + 1));
    assert!(!on(days, 0));
    assert!(!on(0, daily));
    for (days, limit) in [(0, 1), (MAX_DAYS + 1, 1), (1, 0), (1, MAX_DAILY + 1)] {
        let owner = SignedInOwner::for_test();
        assert!(store.set_standing(&owner, "p1", days, limit, 1000).is_err());
    }
}

#[test]
fn the_count_is_of_the_last_24_hours() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("outbound.sqlite3")).unwrap();
    let start = 1_000_000;
    set(&store, 10, 2, start);
    assert!(sent(&store, "xo_1", start));
    assert!(sent(&store, "xo_2", start + 3600));
    assert!(!charge(&store, "xo_3", start + DAY - 1));
    assert!(sent(&store, "xo_4", start + DAY));
    assert!(!charge(&store, "xo_5", start + DAY + 3599));
    // Expired, whatever the count.
    assert!(sent(&store, "xo_6", start + 10 * DAY - 1));
    assert!(!charge(&store, "xo_7", start + 10 * DAY));
}

/// Nothing the owner or time does to the setting, the clock or the rows
/// resets the count.
#[test]
fn nothing_gives_a_send_back() {
    let start = 1_000_000;
    let full = || {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("outbound.sqlite3")).unwrap();
        set(&store, 1, 2, start);
        assert!(charge(&store, "xo_1", start));
        assert!(charge(&store, "xo_2", start));
        (dir, store)
    };
    // Off and on, a longer time, a new grant after it ran out.
    let (_dir, store) = full();
    store.end_standing("p1", start + 1).unwrap();
    assert!(!charge(&store, "xo_3", start + 1));
    set(&store, 30, 2, start + 2);
    assert!(!charge(&store, "xo_3", start + 2));
    // Raised by one, it takes one more.
    set(&store, 30, 3, start + 3);
    assert_eq!(
        store.standing("p1", start + 3).unwrap().unwrap().used_24h,
        2
    );
    assert!(charge(&store, "xo_3", start + 3));
    assert!(!charge(&store, "xo_4", start + 3));
    // Lowered under what is used, none.
    set(&store, 30, 1, start + 4);
    assert!(!charge(&store, "xo_4", start + 4));

    // The clock moved back a day or a year: a setting made in the future is
    // not in force, and made again it still counts the sends of the future.
    for back in [DAY, 365 * DAY] {
        let (_dir, store) = full();
        let at = start - back;
        assert!(!charge(&store, "xo_3", at));
        set(&store, 30, 2, at);
        assert!(!charge(&store, "xo_3", at), "{back}");
    }

    // The outbound rows pruned, or the charges.
    for gone in ["outbound", "standing_text_charges"] {
        let (_dir, store) = full();
        store.execute_for_test(&format!("DELETE FROM {gone}"));
        assert!(!charge(&store, "xo_3", start + 1), "{gone}");
    }
}

/// Whichever single table is lost, reopening the store gives none back.
#[test]
fn losing_any_one_table_gives_none_back() {
    let open = |dir: &tempfile::TempDir| Store::open(&dir.path().join("outbound.sqlite3")).unwrap();
    let tables = open(&tempfile::tempdir().unwrap()).tables_for_test();
    for table in ["standing_text", "standing_text_charges", "ask_findings"] {
        assert!(tables.iter().any(|t| t == table), "{tables:?}");
    }
    for table in tables {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = open(&dir);
            set(&store, 30, 1, 1000);
            assert!(charge(&store, "xo_1", 1000));
            store.execute_for_test(&format!("DROP TABLE {table}"));
        }
        let store = open(&dir);
        assert!(!charge(&store, "xo_2", 1001), "{table} lost");
        set(&store, 30, 1, 1002);
        assert!(
            !charge(&store, "xo_2", 1002),
            "{table} lost, turned on again"
        );
    }
}

/// A store that lost one of the setting's tables may have lost part of the
/// count: below the limit too, nothing goes until the owner turns it on
/// again, and what is left of the count still counts.
#[test]
fn losing_any_of_its_tables_turns_every_setting_off() {
    for table in ["standing_text", "standing_text_charges", "ask_findings"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("outbound.sqlite3");
        {
            let store = Store::open(&path).unwrap();
            set(&store, 30, 5, 1000);
            assert!(charge(&store, "xo_1", 1000));
            store.execute_for_test(&format!("DROP TABLE {table}"));
        }
        // It stays off at the next open, when every table is there again.
        for _ in 0..2 {
            let store = Store::open(&path).unwrap();
            let on = store
                .standing("p1", 1001)
                .unwrap()
                .is_some_and(|s| s.enabled);
            assert!(!on, "{table} lost");
            assert!(!charge(&store, "xo_2", 1001), "{table} lost");
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.charge("xo_1", 1001).unwrap(),
            Charge::Lapsed,
            "{table} lost"
        );
        set(&store, 30, 2, 1002);
        assert_eq!(store.standing("p1", 1002).unwrap().unwrap().used_24h, 1);
        assert!(charge(&store, "xo_2", 1002));
        assert!(!charge(&store, "xo_3", 1002));
    }
}

/// Twelve writers at once, five sends. (One process at a time holds the
/// store: a second open is refused.)
#[test]
fn simultaneous_writers_never_pass_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outbound.sqlite3");
    let store = Store::open(&path).unwrap();
    set(&store, 1, 5, 1000);
    let barrier = std::sync::Barrier::new(12);
    let sent = std::thread::scope(|scope| {
        let writers: Vec<_> = (0..12)
            .map(|n| {
                let (store, barrier) = (&store, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    charge(store, &format!("xo_{n}"), 1000)
                })
            })
            .collect();
        writers
            .into_iter()
            .map(|writer| writer.join().unwrap())
            .filter(|sent| *sent)
            .count()
    });
    assert_eq!(sent, 5);
    // The count outlives a restart.
    drop(store);
    let store = Store::open(&path).unwrap();
    assert!(!charge(&store, "xo_late", 1001));
    assert_eq!(charges(&store), 5);
    assert_eq!(store.count_for_test("SELECT COUNT(*) FROM outbound"), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_proposals_never_pass_the_limit() {
    let env = env().await;
    let (one, token) = standing(&env, 1).await;
    let two = opened(&env, &one.participant_id, &token, "work-2").await;
    let (a, b) = tokio::join!(
        ask(&env, &one, text("Left")),
        ask(&env, &two, text("Right")),
    );
    let of = |state: &str| [&a, &b].iter().filter(|r| r["state"] == state).count();
    assert_eq!((of("sent"), of("awaiting_approval")), (1, 1), "{a} / {b}");
    assert_eq!(charges(&env.state.outbound), 1);
}

#[tokio::test]
async fn a_retry_is_charged_once() {
    let env = env().await;
    let (engagement, _) = standing(&env, 5).await;
    let dispatch = uuid::Uuid::new_v4().to_string();
    let go = || ask_as(&env, &engagement, text("Again"), Some(dispatch.clone()));
    let (a, b) = tokio::join!(go(), go());
    let c = go().await;
    assert_eq!(a["outbound_id"], b["outbound_id"]);
    assert_eq!(a["outbound_id"], c["outbound_id"]);
    assert_eq!(c["state"], "sent", "{c}");
    assert_eq!(charges(&env.state.outbound), 1);
}

// ---- Stops, retries and what changes meanwhile ----

/// A stop right after the charge, or around the dispatch: the sweep finishes
/// that row, sends it once and charges nothing more, even at the limit (the
/// row is already in the count).
#[tokio::test]
async fn recovery_sends_a_charged_row_once_and_charges_nothing_more() {
    for on_its_way in [false, true] {
        let env = env().await;
        let (engagement, _) = standing(&env, 1).await;
        let row = held(&env, &engagement, on_its_way);
        let before = dispatched(&env, &engagement).await;
        sweep(&env).await;
        let after = env.state.outbound.get(&row.id).unwrap().unwrap();
        assert_eq!(after.state, State::Sent, "on its way: {on_its_way}");
        assert_eq!(dispatched(&env, &engagement).await, before + 1);
        assert_eq!(charges(&env.state.outbound), 1);
        assert_eq!(used(&env, &engagement.participant_id), 1);
    }
}

/// Raising, lowering or extending a setting in force is not ending it.
#[tokio::test]
async fn a_changed_setting_still_sends_what_it_had_charged() {
    for on_its_way in [false, true] {
        let env = env().await;
        let (engagement, _) = standing(&env, 5).await;
        let row = held(&env, &engagement, on_its_way);
        turn_on(&env, &engagement.participant_id, 1);
        sweep(&env).await;
        let after = env.state.outbound.get(&row.id).unwrap().unwrap();
        assert_eq!(after.state, State::Sent, "on its way: {on_its_way}");
    }
}

/// Charged, not in the mailbox yet, and the setting ends: the owner is asked,
/// once, and approving sends it once. Turning it on again in between does not
/// carry it.
#[tokio::test]
async fn a_send_the_mailbox_does_not_have_asks_once_the_setting_ended() {
    for ending in [
        "off",
        "expired",
        "off and on",
        "expired and on",
        "setting lost",
    ] {
        for on_its_way in [false, true] {
            let case = format!("{ending}, on its way: {on_its_way}");
            let env = env().await;
            let (engagement, _) = standing(&env, 5).await;
            let pid = engagement.participant_id.clone();
            let row = held(&env, &engagement, on_its_way);
            let store = &env.state.outbound;
            if ending.starts_with("off") {
                env.relay().end_standing_text(&pid).await.unwrap();
            } else if ending.starts_with("expired") {
                run_out(&env);
            } else {
                store.execute_for_test("DELETE FROM standing_text");
            }
            if ending.ends_with("on") {
                turn_on(&env, &pid, 5);
            }
            let before = dispatched(&env, &engagement).await;
            sweep(&env).await;
            assert_eq!(dispatched(&env, &engagement).await, before, "{case}");
            let card = card_of(&env, &row.id);
            let reason = store.get(&row.id).unwrap().unwrap().approval_reason;
            assert_eq!(
                reason.as_deref(),
                Some(super::super::STANDING_ENDED),
                "{case}"
            );
            assert_eq!(charges(store), 1, "{case}: still counted");
            approve(&env, &card).await;
            sweep(&env).await;
            assert_eq!(dispatched(&env, &engagement).await, before + 1, "{case}");
        }
    }
}

/// A send charged a day ago does not go out any more: the owner is asked. One the mailbox already
/// had is kept.
#[tokio::test]
async fn a_send_charged_a_day_ago_asks_unless_it_already_left() {
    for (on_its_way, already_left) in [(false, false), (true, false), (false, true), (true, true)] {
        let case = format!("on its way: {on_its_way}, already left: {already_left}");
        let env = env().await;
        let (engagement, _) = standing(&env, 1).await;
        let row = held(&env, &engagement, on_its_way);
        if already_left {
            env.relay()
                .dispatch_assignment(&row, &engagement)
                .await
                .unwrap();
        }
        env.state.outbound.execute_for_test(&format!(
            "UPDATE standing_text_charges SET charged_at = {0}; \
             UPDATE outbound SET created_at = {0} WHERE id = '{1}'",
            now() - DAY,
            row.id
        ));
        assert_eq!(used(&env, &engagement.participant_id), 1, "it may still go");
        let before = dispatched(&env, &engagement).await;
        if !already_left {
            let sent = env.relay().dispatch_assignment(&row, &engagement).await;
            assert!(matches!(sent, Err(SendFailure::Pending(_))), "{sent:?}");
        }
        sweep(&env).await;
        assert_eq!(dispatched(&env, &engagement).await, before, "{case}");
        if already_left {
            let after = env.state.outbound.get(&row.id).unwrap().unwrap();
            assert_eq!(after.state, State::Sent, "{case}");
            assert_eq!(after.approval_request_id, None, "{case}");
            assert_eq!(used(&env, &engagement.participant_id), 1, "{case}");
        } else {
            // As a card it stops holding its place, and approving it does not
            // take one of today's.
            assert_eq!(used(&env, &engagement.participant_id), 0, "{case}");
            approve(&env, &card_of(&env, &row.id)).await;
            assert_eq!(dispatched(&env, &engagement).await, before + 1, "{case}");
            assert_eq!(used(&env, &engagement.participant_id), 0, "{case}");
        }
    }
}

/// The last check of A at one second under a day, a proposal of B at a day,
/// then A is delivered: B has no place, until a day after A went.
#[test]
fn a_send_that_may_still_go_keeps_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("outbound.sqlite3")).unwrap();
    set(&store, 30, 1, 1000);
    assert!(charge(&store, "xo_a", 1000));
    let on_its_way = |id: &str, at| {
        assert!(store
            .transition(id, State::AwaitingApproval, State::Sending, None, None, at)
            .unwrap());
    };
    on_its_way("xo_a", 1000 + DAY - 1);
    assert_eq!(
        store.charge("xo_a", 1000 + DAY - 1).unwrap(),
        Charge::Until(1000 + DAY)
    );
    assert_eq!(store.charge("xo_a", 1000 + DAY).unwrap(), Charge::Lapsed);
    assert!(!charge(&store, "xo_b", 1000 + DAY));
    let went = 1000 + DAY + 5;
    let confirm = |id: &str, at| {
        store
            .confirm_dispatch(id, "r", "e1", None, "hash", at)
            .unwrap()
    };
    assert!(confirm("xo_a", went));
    assert!(!confirm("xo_a", went + 50), "dated once");
    assert!(!charge(&store, "xo_b", went));
    assert!(!charge(&store, "xo_b", went + DAY - 1));
    assert!(charge(&store, "xo_b", went + DAY));
}

/// How a charged text ended, for [`a_lost_line_gives_no_send_back`].
#[derive(Debug, Clone, Copy)]
enum Ended {
    Delivered,
    /// The mailbox stored it closed, so it was refused.
    Closed,
    Asked,
}

/// A was charged at 1000 and ended at one second under a day; then its charge
/// line is lost. B gets no place until A's 24 hours are over: from its
/// delivery, or, if it asked the owner, from its charge.
fn a_lost_line_gives_no_send_back(ended: Ended, reopened: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outbound.sqlite3");
    let mut store = Store::open(&path).unwrap();
    set(&store, 30, 1, 1000);
    assert!(charge(&store, "xo_a", 1000));
    let at = 1000 + DAY - 1;
    let sending = State::Sending;
    assert!(store
        .transition("xo_a", State::AwaitingApproval, sending, None, None, at)
        .unwrap());
    let from = match ended {
        Ended::Delivered => {
            assert!(store
                .confirm_dispatch("xo_a", "r", "e1", None, "hash", at)
                .unwrap());
            at
        }
        Ended::Closed => {
            store.date_closed_delivery("xo_a", at).unwrap();
            assert!(store
                .transition("xo_a", sending, State::Refused, None, Some("no"), at)
                .unwrap());
            at
        }
        Ended::Asked => {
            let why = super::super::STANDING_ENDED;
            assert!(store.ask_instead("xo_a", why, "card", at).unwrap());
            1000
        }
    };
    store.execute_for_test("DELETE FROM standing_text_charges");
    if reopened {
        drop(store);
        store = Store::open(&path).unwrap();
        assert!(store.standing_in_force("p1", at).unwrap());
    }
    // One second later, or the last second of A's 24 hours.
    for now in [(at + 1).min(from + DAY - 1), from + DAY - 1] {
        assert_eq!(store.standing("p1", now).unwrap().unwrap().used_24h, 1);
        assert!(!charge(&store, "xo_b", now), "{ended:?} {now}");
    }
    assert!(charge(&store, "xo_b", from + DAY), "{ended:?}");
}

#[test]
fn a_lost_line_gives_no_delivered_send_back() {
    a_lost_line_gives_no_send_back(Ended::Delivered, false);
}

#[test]
fn a_lost_line_gives_no_send_back_after_reopening() {
    a_lost_line_gives_no_send_back(Ended::Delivered, true);
}

#[test]
fn a_lost_line_gives_no_closed_delivery_back() {
    a_lost_line_gives_no_send_back(Ended::Closed, false);
}

#[test]
fn a_lost_line_gives_no_text_that_asked_after_all_back() {
    a_lost_line_gives_no_send_back(Ended::Asked, false);
}

/// The other record lost: the line alone keeps the delivery date.
#[test]
fn a_lost_row_gives_no_send_back() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("outbound.sqlite3")).unwrap();
    set(&store, 30, 1, 1000);
    assert!(charge(&store, "xo_a", 1000));
    let went = 1000 + DAY - 1;
    assert!(store
        .transition(
            "xo_a",
            State::AwaitingApproval,
            State::Sending,
            None,
            None,
            went
        )
        .unwrap());
    assert!(store
        .confirm_dispatch("xo_a", "r", "e1", None, "hash", went)
        .unwrap());
    store.execute_for_test("DELETE FROM outbound");
    assert!(!charge(&store, "xo_b", went + DAY - 1));
    assert!(charge(&store, "xo_b", went + DAY));
}

/// One that waits past a day, on its way or not, blocks the next for as long
/// as it may still go. Asking the owner or refusing it lets go of the place.
#[test]
fn a_waiting_charge_older_than_a_day_blocks_the_next() {
    for (on_its_way, refused) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("outbound.sqlite3")).unwrap();
        set(&store, 30, 1, 1000);
        assert!(charge(&store, "xo_a", 1000));
        let mut state = State::AwaitingApproval;
        if on_its_way {
            assert!(store
                .transition("xo_a", state, State::Sending, None, None, 1000)
                .unwrap());
            state = State::Sending;
        }
        let later = 1000 + 3 * DAY;
        assert!(!charge(&store, "xo_b", later));
        assert_eq!(store.standing("p1", later).unwrap().unwrap().used_24h, 1);
        assert!(if refused {
            store
                .transition("xo_a", state, State::Refused, None, Some("no"), later)
                .unwrap()
        } else {
            store.ask_instead("xo_a", "why", "card", later).unwrap()
        });
        assert!(charge(&store, "xo_b", later));
    }
}

/// Make `row` one charged 23 hours ago, and say when.
fn age(env: &Env, row: &Row) -> i64 {
    let at = now() - 23 * 3600;
    env.state.outbound.execute_for_test(&format!(
        "UPDATE standing_text_charges SET charged_at = {at}; \
         UPDATE outbound SET created_at = {at} WHERE id = '{}'",
        row.id
    ));
    at
}

fn charged_at(env: &Env) -> i64 {
    env.state
        .outbound
        .count_for_test("SELECT MAX(charged_at) FROM standing_text_charges")
}

/// An attempt the mailbox did not take leaves the date alone.
#[tokio::test]
async fn a_failed_attempt_does_not_move_the_date() {
    let env = env_with(false).await;
    let (pid, _) = env.participant("dots");
    turn_on(&env, &pid, 1);
    let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let row = held(&env, &engagement, true);
    let at = age(&env, &row);
    let sent = env.relay().dispatch_assignment(&row, &engagement).await;
    assert!(matches!(sent, Err(SendFailure::Pending(_))), "{sent:?}");
    assert_eq!(charged_at(&env), at);
    let after = env.state.outbound.get(&row.id).unwrap().unwrap();
    assert_eq!(after.state, State::Sending);
}

/// The process stopped after the mailbox had it and before it was dated: it
/// kept its place, and recovery dates it no earlier than it went.
#[tokio::test]
async fn recovery_dates_what_the_mailbox_already_had() {
    for on_its_way in [false, true] {
        let env = env().await;
        let (engagement, _) = standing(&env, 1).await;
        let row = held(&env, &engagement, on_its_way);
        let at = age(&env, &row);
        env.relay()
            .dispatch_assignment(&row, &engagement)
            .await
            .unwrap();
        let went = now();
        assert_eq!(charged_at(&env), at, "not before it is recorded");
        let later = |hours: i64| {
            env.state
                .outbound
                .standing(&engagement.participant_id, now() + hours * 3600)
                .unwrap()
                .unwrap()
                .used_24h
        };
        assert_eq!(later(48), 1, "it holds its place");
        sweep(&env).await;
        assert!(charged_at(&env) >= went);
        assert_eq!((later(23), later(25)), (1, 0));
    }
}

/// The setting runs out while the mailbox write waits: the mailbox refuses
/// it, and the owner is asked.
#[tokio::test]
async fn a_write_that_waits_past_the_settings_end_asks() {
    let env = env().await;
    let (engagement, _) = standing(&env, 1).await;
    let row = held(&env, &engagement, false);
    let before = dispatched(&env, &engagement).await;
    let ends = now() + 2;
    env.state
        .outbound
        .execute_for_test(&format!("UPDATE standing_text SET expires_at = {ends}"));
    let relay = env.relay();
    let writes = env.state.outbound.write_gate.lock().await;
    let mut sending = Box::pin(relay.recover_unlinked(&row));
    let wait = std::time::Duration::from_millis(20);
    while now() < ends {
        assert!(tokio::time::timeout(wait, &mut sending).await.is_err());
    }
    let state = env.state.outbound.get(&row.id).unwrap().unwrap().state;
    assert_eq!(state, State::Sending, "it passed its last check");
    drop(writes);
    sending.await;
    assert_eq!(dispatched(&env, &engagement).await, before);
    sweep(&env).await;
    let card = card_of(&env, &row.id);
    assert_eq!(dispatched(&env, &engagement).await, before);
    approve(&env, &card).await;
    assert_eq!(dispatched(&env, &engagement).await, before + 1);
}

/// The time ran out between the mailbox's first check and its write: it holds
/// the request closed. The row is refused, and counts from then, since the
/// participant may read it.
#[tokio::test]
async fn a_send_the_mailbox_closed_at_its_end_still_counts() {
    use crate::collaboration::{RequestRetirement, DISPATCH_AFTER_DEADLINE_EVIDENCE};
    let env = env().await;
    let (engagement, _) = standing(&env, 1).await;
    let row = held(&env, &engagement, true);
    let at = age(&env, &row);
    let id = env
        .relay()
        .dispatch_assignment(&row, &engagement)
        .await
        .unwrap();
    let mailbox = &env.state.collaboration;
    let mut closed = mailbox.row_for_test(&id).await.unwrap();
    closed.status = RequestStatus::Cancelled;
    closed.retirement = Some(RequestRetirement {
        reason: "engagement expired".into(),
        evidence: DISPATCH_AFTER_DEADLINE_EVIDENCE.into(),
        at: time::OffsetDateTime::now_utc(),
        unconfirmed_wake: None,
    });
    mailbox.put_rows_for_test(&[closed]).await;
    sweep(&env).await;
    let after = env.state.outbound.get(&row.id).unwrap().unwrap();
    assert_eq!(after.state, State::Refused, "{after:?}");
    assert!(charged_at(&env) > at);
}

/// Charged 23 hours ago and delivered now, it counts for 24 hours from now.
#[tokio::test]
async fn a_late_delivery_counts_from_when_it_went() {
    let env = env().await;
    let (engagement, _) = standing(&env, 1).await;
    let row = held(&env, &engagement, false);
    age(&env, &row);
    sweep(&env).await;
    let after = env.state.outbound.get(&row.id).unwrap().unwrap();
    assert_eq!(after.state, State::Sent, "{after:?}");
    let later = env
        .state
        .outbound
        .standing(&engagement.participant_id, now() + 2 * 3600)
        .unwrap()
        .unwrap();
    assert_eq!(later.used_24h, 1);
}

/// A build that let an identical request with an input or a basis commit go
/// again stopped before the mailbox had it: this one asks the owner, once.
/// One the mailbox already had is kept.
#[tokio::test]
async fn an_older_builds_undelivered_attachment_asks() {
    for (on_its_way, already_left) in [(false, false), (true, false), (false, true), (true, true)] {
        let case = format!("on its way: {on_its_way}, already left: {already_left}");
        let env = env().await;
        let (pid, token) = env.participant("dots");
        let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
        let payload = Payload::Assignment {
            objective: "Look at this".into(),
            acceptance_criteria: vec!["Answers it".into()],
            basis_revision: Some("0123456789abcdef0123456789abcdef01234567".into()),
            inputs: vec![],
            brief: None,
        };
        let first = ask(&env, &engagement, payload).await;
        approve(&env, &first).await;
        finish(&env, &token, &first).await;
        let repeat = Row {
            id: format!("xo_{}", uuid::Uuid::new_v4().simple()),
            state: State::AwaitingApproval,
            approval_request_id: None,
            request_id: None,
            approval_reason: None,
            card_body: None,
            dispatch_id: Some("repeat".into()),
            ..row(&env, &first)
        };
        env.state.outbound.insert(&repeat).unwrap();
        if on_its_way {
            mark_dispatching(&env, &repeat.id);
        }
        if already_left {
            env.relay()
                .dispatch_assignment(&repeat, &engagement)
                .await
                .unwrap();
        }
        let before = dispatched(&env, &engagement).await;
        sweep(&env).await;
        assert_eq!(dispatched(&env, &engagement).await, before, "{case}");
        if already_left {
            let after = env.state.outbound.get(&repeat.id).unwrap().unwrap();
            assert_eq!(after.state, State::Sent, "{case}");
            assert_eq!(after.approval_request_id, None, "{case}");
        } else {
            approve(&env, &card_of(&env, &repeat.id)).await;
            assert_eq!(dispatched(&env, &engagement).await, before + 1, "{case}");
        }
    }
}

/// The very last check, in the function that writes to the mailbox: it ended
/// after every earlier one, or can no longer be read.
#[tokio::test]
async fn the_mailbox_write_itself_checks_again() {
    for unreadable in [false, true] {
        let env = env().await;
        let (engagement, _) = standing(&env, 5).await;
        let row = held(&env, &engagement, true);
        if unreadable {
            env.state
                .outbound
                .execute_for_test("ALTER TABLE standing_text RENAME TO gone");
        } else {
            run_out(&env);
        }
        let before = dispatched(&env, &engagement).await;
        let sent = env.relay().dispatch_assignment(&row, &engagement).await;
        assert!(matches!(sent, Err(SendFailure::Pending(_))), "{sent:?}");
        sweep(&env).await;
        assert_eq!(dispatched(&env, &engagement).await, before);
        if unreadable {
            // It waits as it was, and goes once the setting reads again.
            env.state
                .outbound
                .execute_for_test("ALTER TABLE gone RENAME TO standing_text");
            sweep(&env).await;
            assert_eq!(dispatched(&env, &engagement).await, before + 1);
        } else {
            card_of(&env, &row.id);
        }
    }
}

/// A delivery is being written when the setting runs out, and a sweep that
/// read the row before the delivery took it up works on it too: it went once,
/// without a card, and is not taken for a text the owner approved.
#[tokio::test]
async fn a_sweep_leaves_alone_what_is_being_written_to_the_mailbox() {
    let env = env().await;
    let (engagement, token) = standing(&env, 5).await;
    let row = held(&env, &engagement, false);
    let before = dispatched(&env, &engagement).await;
    let (sender, sweeper) = (env.relay(), env.relay());
    let writes = env.state.outbound.write_gate.lock().await;
    let mut sending = Box::pin(sender.recover_unlinked(&row));
    let state = || env.state.outbound.get(&row.id).unwrap().unwrap().state;
    while state() != State::Sending {
        let wait = std::time::Duration::from_millis(20);
        assert!(tokio::time::timeout(wait, &mut sending).await.is_err());
    }
    run_out(&env);
    let mut sweeping = Box::pin(sweeper.recover_unlinked(&row));
    let wait = std::time::Duration::from_millis(200);
    let swept = tokio::time::timeout(wait, &mut sweeping).await.is_ok();
    assert_eq!(state(), State::Sending, "the sweep changed the row");
    drop(writes);
    sending.await;
    if !swept {
        sweeping.await;
    }
    sweep(&env).await;
    let after = env.state.outbound.get(&row.id).unwrap().unwrap();
    assert_eq!(after.state, State::Sent);
    assert_eq!((after.card_body, after.approval_request_id), (None, None));
    assert_eq!(dispatched(&env, &engagement).await, before + 1);
    finish(&env, &token, &json!({"outbound_id": row.id})).await;
    let again = ask(&env, &engagement, row.payload.clone()).await;
    assert_eq!(again["state"], "awaiting_approval", "{again}");
}

/// Each way of sending read the row before the lock, and it was made to ask
/// the owner meanwhile: nothing goes out from the older copy.
#[tokio::test]
async fn an_older_copy_of_a_row_that_asks_now_sends_nothing() {
    for on_its_way in [false, true] {
        let env = env().await;
        let (engagement, _) = standing(&env, 5).await;
        let row = held(&env, &engagement, on_its_way);
        let before = dispatched(&env, &engagement).await;
        let relay = env.relay();
        let lock = super::super::SENDING.lock().await;
        let mut sending: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + '_>> =
            if on_its_way {
                Box::pin(relay.recover_dispatching())
            } else {
                Box::pin(async {
                    let sent = relay.execute(&row, &super::super::Blocked::default()).await;
                    assert!(matches!(sent, Err(SendFailure::Pending(_))), "{sent:?}");
                })
            };
        let wait = std::time::Duration::from_millis(50);
        assert!(tokio::time::timeout(wait, &mut sending).await.is_err());
        assert!(relay
            .ask_instead(&row, &engagement, super::super::STANDING_ENDED)
            .unwrap());
        drop(lock);
        sending.await;
        assert_eq!(dispatched(&env, &engagement).await, before);
        sweep(&env).await;
        card_of(&env, &row.id);
    }
}

/// Turning it off makes cards of what was not sent, before any sweep: a
/// released build started next finds nothing it would send by itself. What
/// has left stays, and another participant's is untouched.
#[tokio::test]
async fn turning_it_off_makes_cards_of_what_was_not_sent() {
    for on_its_way in [false, true] {
        let env = env().await;
        let (engagement, token) = standing(&env, 5).await;
        let pid = engagement.participant_id.clone();
        let end = format!("/api/external/participants/{pid}/end-standing-text");
        let (other, other_token) = env.participant("muse");
        turn_on(&env, &other, 5);
        let others = opened(&env, &other, &other_token, "work-2").await;
        let left = held(&env, &engagement, on_its_way);
        env.relay()
            .dispatch_assignment(&left, &engagement)
            .await
            .unwrap();
        let unsent = held(&env, &engagement, on_its_way);
        let others = held(&env, &others, on_its_way);
        let before = dispatched(&env, &engagement).await;
        let (status, reply) = env.post(&end, TOKEN, &json!({})).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply, json!({"ended": pid, "unsent_left": 0}));
        let card = card_of(&env, &unsent.id);
        let stored = |id: &str| env.state.outbound.get(id).unwrap().unwrap();
        assert!(stored(&unsent.id).card_body.is_some());
        assert_eq!(used(&env, &pid), 2, "both still count");
        for same in [&left, &others] {
            assert_eq!(stored(&same.id).state, same.state);
            assert_eq!(stored(&same.id).card_body, None);
        }
        sweep(&env).await;
        assert_eq!(stored(&left.id).state, State::Sent);
        assert_eq!(dispatched(&env, &engagement).await, before);
        finish(&env, &token, &json!({"outbound_id": left.id})).await;
        approve(&env, &card).await;
        assert_eq!(dispatched(&env, &engagement).await, before + 1);
    }
}

/// What it could not turn into a card is said, not passed over; one whose
/// engagement is closed is refused, and is not left.
#[tokio::test]
async fn turning_it_off_says_what_it_could_not_make_ask() {
    let env = env().await;
    let (engagement, _) = standing(&env, 5).await;
    let pid = engagement.participant_id.clone();
    let end = format!("/api/external/participants/{pid}/end-standing-text");
    let (damaged, closed) = (
        held(&env, &engagement, false),
        held(&env, &engagement, true),
    );
    let store = &env.state.outbound;
    store.execute_for_test(&format!(
        "UPDATE outbound SET payload = 'x' WHERE id = '{}'",
        damaged.id
    ));
    let path = format!("/api/external/engagements/{}/revoke", engagement.id);
    let (status, _) = env.post(&path, TOKEN, &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, reply) = env.post(&end, TOKEN, &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply, json!({"ended": pid, "unsent_left": 1}));
    let closed = store.get(&closed.id).unwrap().unwrap();
    assert_eq!((closed.state, closed.card_body), (State::Refused, None));
    store.execute_for_test("ALTER TABLE outbound RENAME TO gone");
    let (_, reply) = env.post(&end, TOKEN, &json!({})).await;
    assert_eq!(reply, json!({"ended": pid, "unsent_left": null}));
}

/// The mailbox already had it when the process stopped: it is recorded as
/// sent, whatever became of the setting.
#[tokio::test]
async fn a_delivery_already_made_is_kept() {
    for on_its_way in [false, true] {
        let env = env().await;
        let (engagement, _) = standing(&env, 5).await;
        let row = held(&env, &engagement, on_its_way);
        env.relay()
            .dispatch_assignment(&row, &engagement)
            .await
            .unwrap();
        let before = dispatched(&env, &engagement).await;
        env.relay()
            .end_standing_text(&engagement.participant_id)
            .await
            .unwrap();
        sweep(&env).await;
        let after = env.state.outbound.get(&row.id).unwrap().unwrap();
        assert_eq!(after.state, State::Sent, "on its way: {on_its_way}");
        assert_eq!(after.approval_request_id, None);
        assert_eq!(dispatched(&env, &engagement).await, before);
    }
}

/// New text just after the setting ran out, was used up or was turned off.
#[tokio::test]
async fn new_text_asks_right_after_it_ends() {
    for ending in ["expired", "used up", "off"] {
        let env = env().await;
        let (engagement, token) = standing(&env, 1).await;
        match ending {
            "expired" => run_out(&env),
            "used up" => {
                let sent = ask(&env, &engagement, text("The one")).await;
                assert_eq!(sent["state"], "sent", "{sent}");
                finish(&env, &token, &sent).await;
            }
            _ => {
                env.relay()
                    .end_standing_text(&engagement.participant_id)
                    .await
                    .unwrap();
            }
        }
        let asked = ask(&env, &engagement, text("After")).await;
        assert_eq!(asked["state"], "awaiting_approval", "{ending}: {asked}");
        assert!(asked["approval_request_id"].is_string(), "{asked}");
    }
}

#[tokio::test]
async fn the_token_and_the_session_turn_it_off_and_a_device_does_not() {
    let env = signed_in_env().await;
    let (pid, _) = env.participant("dots");
    let end = format!("/api/external/participants/{pid}/end-standing-text");
    turn_on(&env, &pid, 5);
    let device = device_token(&env).await;
    let refused = vec![("authorization", format!("Bearer {device}"))];
    for headers in [vec![], refused, browser(&env, Via::ViewerGroup)] {
        let (status, _) = call(&env, "POST", &end, &headers, &json!({})).await;
        assert!(!status.is_success(), "{status}");
        assert!(env.state.outbound.standing_in_force(&pid, now()).unwrap());
    }
    for headers in [vec![token_header()], browser(&env, Via::Group)] {
        turn_on(&env, &pid, 5);
        // Again is fine.
        for _ in 0..2 {
            let (status, reply) = call(&env, "POST", &end, &headers, &json!({})).await;
            assert_eq!(status, StatusCode::OK, "{reply}");
            assert_eq!(reply, json!({"ended": pid, "unsent_left": 0}));
            let now = env.state.outbound.standing(&pid, now()).unwrap().unwrap();
            assert!(!now.enabled);
        }
    }
    let unknown = "/api/external/participants/nobody/end-standing-text";
    let (status, _) = call(&env, "POST", unknown, &[token_header()], &json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A setting that cannot be read can still be turned off, or says it was not.
#[tokio::test]
async fn turning_off_what_cannot_be_read_works_or_fails_loudly() {
    let env = env().await;
    let (pid, _) = env.participant("dots");
    let end = format!("/api/external/participants/{pid}/end-standing-text");
    let store = &env.state.outbound;
    turn_on(&env, &pid, 5);
    store.execute_for_test("UPDATE standing_text SET expires_at = 'soon', daily_limit = 'x'");
    assert!(store.standing(&pid, now()).is_err());
    let (status, reply) = env.post(&end, TOKEN, &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        store.count_for_test("SELECT COUNT(*) FROM standing_text WHERE enabled != 0"),
        0
    );
    store.execute_for_test("DROP TABLE standing_text");
    let (status, reply) = env.post(&end, TOKEN, &json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
}

/// A charged row is listed as `unasked` only once the mailbox has it: not
/// while it waits or is on its way, with a missing or blank request id, or
/// refused.
#[tokio::test]
async fn the_outbound_list_says_unasked_only_of_what_was_sent() {
    async fn unasked(env: &Env, id: &str) -> Option<Value> {
        assert!(env.state.outbound.charged_rows().unwrap().contains(id));
        let (status, listed) = env.get("/api/external/outbound", TOKEN).await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        let rows = listed["outbound"].as_array().unwrap();
        let row = rows.iter().find(|row| row["id"] == id).unwrap();
        row.get("unasked").cloned()
    }
    for on_its_way in [false, true] {
        let env = env().await;
        let (engagement, _) = standing(&env, 5).await;
        let row = held(&env, &engagement, on_its_way);
        // `mark_dispatching` dates the row to 1970, outside the list's window.
        env.state.outbound.execute_for_test(&format!(
            "UPDATE outbound SET updated_at = {} WHERE id = '{}'",
            now(),
            row.id
        ));
        assert_eq!(unasked(&env, &row.id).await, None, "{on_its_way}");
        sweep(&env).await;
        let sent = env.state.outbound.get(&row.id).unwrap().unwrap();
        assert_eq!(sent.state, State::Sent, "{sent:?}");
        assert_eq!(unasked(&env, &row.id).await, Some(json!(true)));
        for change in [
            "state = 'refused'",
            "state = 'sent', request_id = ''",
            "request_id = ' \t\n'",
            "request_id = NULL",
        ] {
            env.state.outbound.execute_for_test(&format!(
                "UPDATE outbound SET {change} WHERE id = '{}'",
                row.id
            ));
            assert_eq!(unasked(&env, &row.id).await, None, "{change}");
        }
    }
}

/// Whether a row went unasked cannot be told: the list fails rather than show
/// it as one the owner approved.
#[tokio::test]
async fn the_outbound_list_fails_rather_than_hide_an_unasked_send() {
    let env = env().await;
    let (engagement, _) = standing(&env, 1).await;
    ask(&env, &engagement, text("Second question")).await;
    env.state
        .outbound
        .execute_for_test("DROP TABLE ask_findings");
    let (status, reply) = env.get("/api/external/outbound", TOKEN).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
}

/// A page from before this sends the count that used to go with an approval:
/// the whole answer is refused, so nothing is approved by halves.
#[tokio::test]
async fn an_old_pages_allowance_is_refused() {
    let env = env().await;
    let (pid, _) = env.participant("dots");
    let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let first = ask(&env, &engagement, text("First question")).await;
    let id = first["approval_request_id"].as_str().unwrap();
    let (status, reply) = env
        .post(
            &format!("/api/decisions/requests/{id}"),
            TOKEN,
            &json!({"answer": "", "approval": "approved", "allow_text": 5}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    sweep(&env).await;
    assert_eq!(row(&env, &first).state, State::AwaitingApproval);
    assert_eq!(env.state.outbound.standing(&pid, now()).unwrap(), None);
}

/// Revoked while a charged send waits: it is refused, never sent. The same
/// name, or the same device, taken on again is a new participant with the
/// setting off and nothing counted.
#[tokio::test]
async fn a_revoked_participant_gets_nothing_and_comes_back_with_it_off() {
    let env = env().await;
    let device = device_token(&env).await;
    let device_id = env.state.devices.list()[0].id.clone();
    let link = json!({"device": device_id, "name": "dots"});
    let mut ids = Vec::new();
    for _ in 0..2 {
        let (status, linked) = env
            .post("/api/external/participants/link", TOKEN, &link)
            .await;
        assert_eq!(status, StatusCode::OK, "{linked}");
        let pid = linked["participant"]["id"].as_str().unwrap().to_owned();
        assert_eq!(env.state.outbound.standing(&pid, now()).unwrap(), None);
        let engagement = opened(&env, &pid, &device, WORK).await;
        // Off: the next text asks.
        let asked = ask(&env, &engagement, text("Second question")).await;
        assert_eq!(asked["state"], "awaiting_approval", "{asked}");
        turn_on(&env, &pid, 5);
        assert_eq!(used(&env, &pid), 0);
        let row = held(&env, &engagement, false);
        let (status, _) = env
            .post(
                &format!("/api/external/participants/{pid}/revoke"),
                TOKEN,
                &json!({}),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        sweep(&env).await;
        let after = env.state.outbound.get(&row.id).unwrap().unwrap();
        assert_eq!(after.state, State::Refused, "{after:?}");
        let late = relay(&env, Some(&[ACCOUNT]))
            .propose(&agent(None), &engagement, "dots", text("Late"), None)
            .await;
        assert!(late.is_err(), "{late:?}");
        ids.push(pid);
    }
    assert_ne!(ids[0], ids[1]);
    let (_, listed) = env.get("/api/external/participants", TOKEN).await;
    for participant in listed["participants"].as_array().unwrap() {
        assert_eq!(participant["standing_text"], Value::Null, "{participant}");
    }
}

/// An engagement closed or run out before its charged send went out.
#[tokio::test]
async fn a_charged_send_of_a_closed_engagement_is_refused() {
    let env = env().await;
    let (engagement, _) = standing(&env, 5).await;
    let row = held(&env, &engagement, false);
    let path = format!("/api/external/engagements/{}/revoke", engagement.id);
    let (status, _) = env.post(&path, TOKEN, &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    sweep(&env).await;
    let after = env.state.outbound.get(&row.id).unwrap().unwrap();
    assert_eq!(after.state, State::Refused, "{after:?}");
    // A new engagement on the same Work asks first, with the setting on.
    let pid = &engagement.participant_id;
    let fresh = env.engage(pid, "local", WORK, InputLevel::Excerpts);
    let first = ask(&env, &fresh, text("After")).await;
    assert_eq!(first["state"], "awaiting_approval", "{first}");
}

/// The setting or the count cannot be read, or the charge cannot be written:
/// the owner is asked, and nothing went out.
#[tokio::test]
async fn a_store_failure_asks_the_owner() {
    for damage in [
        "DROP TABLE standing_text",
        "DROP TABLE standing_text_charges",
        "UPDATE standing_text SET daily_limit = 'many'",
        "UPDATE standing_text SET daily_limit = 1000",
        "UPDATE standing_text SET expires_at = expires_at + 86400",
        "CREATE TRIGGER no_charge BEFORE INSERT ON standing_text_charges \
         BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    ] {
        let env = env().await;
        let (engagement, _) = standing(&env, 5).await;
        env.state.outbound.execute_for_test(damage);
        let before = dispatched(&env, &engagement).await;
        let asked = ask(&env, &engagement, text("Second question")).await;
        assert_eq!(asked["state"], "awaiting_approval", "{damage}: {asked}");
        assert!(asked["approval_request_id"].is_string(), "{asked}");
        assert_eq!(row(&env, &asked).request_id, None);
        assert_eq!(dispatched(&env, &engagement).await, before, "{damage}");
    }
}

// ---- A text sent without asking is not an approved one ----

#[tokio::test]
async fn a_text_sent_without_asking_is_not_an_approved_text() {
    let env = env().await;
    let (engagement, token) = standing(&env, 1).await;
    let sent = ask(&env, &engagement, text("Same words")).await;
    assert_eq!(sent["state"], "sent", "{sent}");
    finish(&env, &token, &sent).await;
    // Nor does the bookkeeping repair, not even after a released build ran on
    // this store and recorded it.
    let hash = text("Same words").approval_hash();
    let store = &env.state.outbound;
    store.approve_payload(&engagement.id, &hash, 1).unwrap();
    env.relay().process_approvals().await;
    assert!(!store.payload_approved(&engagement.id, &hash).unwrap());
    let approved = text("First question").approval_hash();
    assert!(store.payload_approved(&engagement.id, &approved).unwrap());
    let again = ask(&env, &engagement, text("Same words")).await;
    assert_eq!(again["state"], "awaiting_approval", "{again}");
}

/// A rollback: a text goes out without asking, the released build records it as
/// approved and sends it again on its own, and this build comes back. Neither
/// that record nor the uncharged repeat is the owner's approval, before the
/// first repair or after it; the owner's own approval of the text is.
#[tokio::test]
async fn a_released_builds_repeat_of_an_unseen_text_is_no_approval() {
    let env = env().await;
    let (engagement, token) = standing(&env, 1).await;
    let sent = ask(&env, &engagement, text("Same words")).await;
    assert_eq!(sent["state"], "sent", "{sent}");
    finish(&env, &token, &sent).await;
    let store = &env.state.outbound;
    let hash = text("Same words").approval_hash();
    store.approve_payload(&engagement.id, &hash, 1).unwrap();
    let repeat = Row {
        id: format!("xo_{}", uuid::Uuid::new_v4().simple()),
        engagement_id: engagement.id.clone(),
        participant_id: engagement.participant_id.clone(),
        payload: text("Same words"),
        state: State::Sent,
        request_id: Some("xdispatch-00000000-0000-0000-0000-000000000009-x".into()),
        ..stored("", Some("repeat"))
    };
    store.insert(&repeat).unwrap();

    // Before any sweep: the gate itself.
    assert!(!store.payload_approved(&engagement.id, &hash).unwrap());
    env.relay()
        .repair_sent_bookkeeping(&mut super::super::Blocked::default());
    assert!(!store.payload_approved(&engagement.id, &hash).unwrap());
    assert_eq!(
        store.count_for_test(&format!(
            "SELECT COUNT(*) FROM approved_payloads WHERE payload_hash = '{hash}'"
        )),
        0,
        "nothing is left for the next rollback either"
    );
    let asked = ask(&env, &engagement, text("Same words")).await;
    assert_eq!(asked["state"], "awaiting_approval", "{asked}");

    // The owner approves exactly that text: from then on it goes directly.
    approve(&env, &asked).await;
    finish(&env, &token, &asked).await;
    env.relay().process_approvals().await;
    assert!(store.payload_approved(&engagement.id, &hash).unwrap());
    let again = ask(&env, &engagement, text("Same words")).await;
    assert_eq!(again["state"], "sent", "{again}");
    assert_eq!(charges(store), 1);
}

/// The same rollback, stopped before the released build's repeat reached the
/// mailbox (waiting without a card, or marked on its way): this build asks the
/// owner before it writes it, once. A repeat the mailbox already has is kept.
#[tokio::test]
async fn an_interrupted_repeat_of_an_unseen_text_asks_unless_it_already_left() {
    for (on_its_way, already_left) in [(false, false), (true, false), (false, true), (true, true)] {
        let case = format!("on its way: {on_its_way}, already left: {already_left}");
        let env = env().await;
        let (engagement, token) = standing(&env, 1).await;
        let sent = ask(&env, &engagement, text("Same words")).await;
        finish(&env, &token, &sent).await;
        let store = &env.state.outbound;
        let hash = text("Same words").approval_hash();
        store.approve_payload(&engagement.id, &hash, 1).unwrap();
        let first = row(&env, &sent);
        let repeat = Row {
            id: format!("xo_{}", uuid::Uuid::new_v4().simple()),
            state: State::AwaitingApproval,
            request_id: None,
            approval_reason: None,
            dispatch_id: Some("repeat".into()),
            ..first
        };
        store.insert(&repeat).unwrap();
        if on_its_way {
            mark_dispatching(&env, &repeat.id);
        }
        if already_left {
            env.relay()
                .dispatch_assignment(&repeat, &engagement)
                .await
                .unwrap();
        }
        let before = dispatched(&env, &engagement).await;
        for _ in 0..3 {
            env.relay().process_approvals().await;
        }
        assert_eq!(dispatched(&env, &engagement).await, before, "{case}");
        let now = store.get(&repeat.id).unwrap().unwrap();
        if already_left {
            assert_eq!(now.state, State::Sent, "{case}");
            assert!(now.approval_request_id.is_none(), "{case}");
            continue;
        }
        assert_eq!(now.state, State::AwaitingApproval, "{case}");
        assert_eq!((now.request_id, now.note), (None, None), "{case}");
        let card = json!({
            "outbound_id": repeat.id,
            "approval_request_id": now.approval_request_id.expect("a card asks the owner"),
        });
        // Approved, it goes out like any other.
        approve(&env, &card).await;
        assert_eq!(dispatched(&env, &engagement).await, before + 1, "{case}");
        assert!(store.payload_approved(&engagement.id, &hash).unwrap());
    }
}

/// An installed host's store has none of the tables: opening it adds them,
/// keeps every row and the schema version (a build before this one, which
/// drops the tables of any other version, still opens it).
#[test]
fn a_released_store_gains_the_tables_and_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outbound.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store.insert(&stored("xo_old", Some("d1"))).unwrap();
        store.approve_payload("e1", "hash", 1).unwrap();
        store.execute_for_test(
            "DROP TABLE standing_text; DROP TABLE standing_text_charges; \
             DROP TABLE ask_findings;",
        );
    }
    for _ in 0..2 {
        let store = Store::open(&path).unwrap();
        assert!(store.get("xo_old").unwrap().is_some());
        assert!(store.payload_approved("e1", "hash").unwrap());
        assert_eq!(store.standing("p1", 1).unwrap(), None);
        assert!(store.ask_findings().unwrap().is_empty());
        assert_eq!(
            store.count_for_test("SELECT user_version FROM pragma_user_version"),
            4
        );
    }
}

/// A store of another version is reset: the setting goes, the count stays.
#[test]
fn a_version_reset_turns_it_off_and_keeps_the_count() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outbound.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        set(&store, 30, 1, 1000);
        assert!(charge(&store, "xo_1", 1000));
        store.execute_for_test("PRAGMA user_version = 3");
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.standing("p1", 1000).unwrap(), None);
    set(&store, 30, 1, 1001);
    assert!(!charge(&store, "xo_2", 1001));
}
