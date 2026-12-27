//! `person_cleanup_attested_v1` over IPC: a hub-signed Seen or "waiting
//! outside" acts once, on one card, whoever runs the relay that carried it.
use super::*;
use crate::collaboration::{
    ApprovalCredential, HumanAction, NewRequest, Participant, RequestStatus,
};
use crate::collaboration_audit::CollaborationAuditOperation;
use crate::owner_attestation::person::{PersonAction, PersonClaims, PersonOp, DAEMON_CAPABILITY};
use time::OffsetDateTime;

fn asker(session: &str) -> Participant {
    Participant {
        server_started_at: None,
        agent_session_id: session.into(),
        pane: "%1".into(),
        socket: Some("default".into()),
        room: collaboration::RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        },
        console: false,
        ..Participant::operator_console()
    }
}

async fn card(mailbox: &CollaborationStore, fyi: bool, session: &str) -> String {
    let request = NewRequest {
        body: "The nightly build is green.".into(),
        human_action: Some(HumanAction::Information),
        fyi,
        ..NewRequest::default()
    };
    let to = Participant::operator_console();
    mailbox
        .create(asker(session), to, request)
        .await
        .unwrap()
        .id
}

fn seen(id: &str) -> PersonAction {
    PersonAction::Seen {
        request_id: id.into(),
        surface: "web".into(),
    }
}

fn outside(id: &str, generation: u64, days: Option<i64>) -> PersonAction {
    PersonAction::Outside {
        request_id: id.into(),
        generation,
        waiting: days.map(|days| collaboration::outside::Plan {
            note: Some("asked the vendor".into()),
            recheck_at: OffsetDateTime::now_utc() + time::Duration::days(days),
        }),
    }
}

/// An operator's claims for `action`, valid now.
fn claims(trust: &Trust, action: &PersonAction) -> PersonClaims {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    PersonClaims {
        v: oa::VERSION,
        op: PersonOp::Cleanup,
        jti: uuid::Uuid::new_v4().to_string(),
        issuer_node: trust.hub_node.clone(),
        issuer_label: "hub".into(),
        audience_node: trust.own.clone(),
        iat: now,
        exp: now + oa::LIFETIME_SECS,
        kind: action.kind(),
        credential: ApprovalCredential::OperatorSession,
        actor: "web:operator".into(),
        device_id: None,
        scope: None,
        action_sha256: oa::content_digest(&action.encode()),
    }
}

fn by_device(mut claims: PersonClaims, scope: &str) -> PersonClaims {
    claims.credential = ApprovalCredential::PairedDevice;
    claims.actor = "app:phone#12345678".into();
    claims.device_id = Some("dev_phone".into());
    claims.scope = Some(scope.into());
    claims
}

struct Host {
    _dir: tempfile::TempDir,
    trust: Trust,
    mailbox: Arc<CollaborationStore>,
    audit: Arc<crate::collaboration_audit::CollaborationAuditLog>,
    client: Client,
    stop: broadcast::Sender<()>,
    serving: tokio::task::JoinHandle<()>,
}

impl Host {
    async fn start() -> Self {
        Self::with_panes(Vec::new()).await
    }

    async fn with_panes(panes: Vec<PaneInfo>) -> Self {
        let dir = tempdir().unwrap();
        let socket = dir.path().join("person.sock");
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let audit = CollaborationAuditLog::in_memory();
        let trust = trust();
        let backend: SharedBackend = Arc::new(CollaborationTestBackend { panes });
        let server = Server::new(socket.clone(), Store::shared())
            .with_backends(vec![backend])
            .with_collaboration(mailbox.clone())
            .with_collaboration_audit(audit.clone())
            .with_owner_trust(Some(trust.paths.clone()));
        let (stop, rx) = broadcast::channel(1);
        let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
        wait_for_socket(&socket).await;
        Self {
            _dir: dir,
            trust,
            mailbox,
            audit,
            client: Client::new(socket),
            stop,
            serving,
        }
    }

    async fn send(
        &self,
        action: &str,
        attestation: &Attestation,
    ) -> Result<Option<collaboration::fyi::SeenOutcome>, String> {
        self.client
            .person_cleanup_attested(&console(), action, attestation)
            .await
            .map_err(|error| error.to_string())
    }

    async fn sign_and_send(
        &self,
        action: &PersonAction,
        claims: &PersonClaims,
    ) -> Result<Option<collaboration::fyi::SeenOutcome>, String> {
        let attestation = self.trust.hub.sign_person(claims);
        self.send(&action.encode(), &attestation).await
    }

    async fn row(&self, id: &str) -> collaboration::CollaborationRequest {
        let console = Participant::operator_console();
        self.mailbox.peek_for(&console, id).await.unwrap()
    }

    async fn audited(&self) -> Vec<crate::collaboration_audit::CollaborationAuditEntry> {
        self.audit.flush().await;
        self.audit.entries().await
    }

    async fn end(self) {
        let _ = self.stop.send(());
        self.serving.await.unwrap();
    }
}

#[tokio::test]
async fn a_signed_seen_and_waiting_outside_act_on_this_host() {
    let host = Host::start().await;
    let hello = host.client.hello(Duration::from_secs(3)).await.unwrap();
    assert!(hello.capabilities.iter().any(|c| c == DAEMON_CAPABILITY));

    let fyi = card(&host.mailbox, true, "s-1").await;
    let action = seen(&fyi);
    let signed = claims(&host.trust, &action);
    let marked = host.sign_and_send(&action, &signed).await.unwrap().unwrap();
    assert_eq!(marked.request_id, fyi);
    assert_eq!(marked.seen.by.as_deref(), Some("web:operator"));
    assert_eq!(host.row(&fyi).await.status, RequestStatus::Completed);

    let question = card(&host.mailbox, false, "s-1").await;
    let generation = host.row(&question).await.generation();
    let action = outside(&question, generation, Some(1));
    let device = by_device(claims(&host.trust, &action), "decide");
    assert_eq!(host.sign_and_send(&action, &device).await.unwrap(), None);
    let waiting = host.row(&question).await;
    assert!(waiting.waiting_outside(OffsetDateTime::now_utc()));
    // And back, on the generation the person now sees.
    let action = outside(&question, waiting.generation(), None);
    let back = claims(&host.trust, &action);
    host.sign_and_send(&action, &back).await.unwrap();
    assert!(host.row(&question).await.waiting_on_you.is_none());

    // The audit names the hub it verified, not only what the relay said.
    let audited = host.audited().await;
    let entry = |operation| audited.iter().find(|entry| entry.operation == operation);
    let entry_seen = entry(CollaborationAuditOperation::DecisionSeen).unwrap();
    let attested = entry_seen.attested.as_ref().unwrap();
    assert_eq!(attested.hub_node, host.trust.hub_node);
    assert_eq!(attested.attestation_id, signed.jti);
    assert_eq!(entry_seen.request_id.as_deref(), Some(fyi.as_str()));
    assert!(audited.iter().any(|entry| {
        entry.operation == CollaborationAuditOperation::DecisionOutside
            && entry.via_fleet.as_ref().is_some_and(|via| via.device)
            && entry.attested.as_ref().and_then(|a| a.device_id.as_deref()) == Some("dev_phone")
    }));
    host.end().await;
}

/// Every way a signed action can be wrong leaves the card as it was.
#[tokio::test]
async fn a_misused_attestation_is_refused_and_changes_nothing() {
    let host = Host::start().await;
    let fyi = card(&host.mailbox, true, "s-1").await;
    let action = seen(&fyi);
    let good = claims(&host.trust, &action);
    let edit = |change: &dyn Fn(&mut PersonClaims)| {
        let mut claims = good.clone();
        change(&mut claims);
        claims
    };
    let stranger = crate::fleet::NodeId::generate();
    let day = 24 * 60 * 60;
    let wrong = [
        ("unknown hub", edit(&|c| c.issuer_node = stranger.clone())),
        (
            "another host",
            edit(&|c| c.audience_node = stranger.clone()),
        ),
        (
            "expired",
            edit(&|c| (c.iat, c.exp) = (c.iat - day, c.exp - day)),
        ),
        ("before tendd started", edit(&|c| c.iat -= 30)),
        ("too long", edit(&|c| c.exp += day)),
        (
            "other kind",
            edit(&|c| c.kind = outside(&fyi, 0, None).kind()),
        ),
        (
            "other action",
            edit(&|c| c.action_sha256 = oa::content_digest("{}")),
        ),
        ("unknown scope", by_device(good.clone(), "read")),
        (
            "device without id",
            edit(&|c| c.credential = ApprovalCredential::PairedDevice),
        ),
        (
            "operator with a device",
            edit(&|c| c.device_id = Some("dev_x".into())),
        ),
    ];
    for (why, claims) in &wrong {
        let error = host.sign_and_send(&action, claims).await.unwrap_err();
        assert!(error.contains(oa::REFUSED), "{why}: {error}");
    }
    // Signed by a key this host does not have for that hub.
    let forged = HubKey::from_seed(12).sign_person(&good);
    let error = host.send(&action.encode(), &forged).await.unwrap_err();
    assert!(error.contains("signature"), "{error}");
    // One byte of the action changed after signing.
    let changed = action.encode().replace("web", "mac");
    let error = host
        .send(&changed, &host.trust.hub.sign_person(&good))
        .await;
    assert!(error.unwrap_err().contains("differs from what was signed"));
    // Only the console sends one.
    let from_pane = host
        .client
        .person_cleanup_attested(
            &pane_origin("%1"),
            &action.encode(),
            &host.trust.hub.sign_person(&good),
        )
        .await;
    assert!(from_pane.is_err());
    assert_eq!(host.row(&fyi).await.status, RequestStatus::Queued);
    assert!(host.audited().await.iter().all(|e| e.attested.is_none()));
    host.end().await;
}

#[tokio::test]
async fn an_attestation_acts_once_and_only_as_what_it_is() {
    let host = Host::start().await;
    let question = card(&host.mailbox, false, "s-1").await;
    let generation = host.row(&question).await.generation();
    let action = outside(&question, generation, Some(1));
    let once = host.trust.hub.sign_person(&claims(&host.trust, &action));
    host.send(&action.encode(), &once).await.unwrap();
    let again = host.send(&action.encode(), &once).await.unwrap_err();
    assert!(again.contains("already used"), "{again}");

    // Not a decision, and an approval is not one of these.
    let approval_card = approval_card(&host.mailbox).await;
    let approved = approval_input(
        &approval_card,
        collaboration::ApprovalDecision::Approved,
        "Ok",
    );
    let approval = sign_approval(&host.trust, &approved);
    let error = host.send(&action.encode(), &approval).await.unwrap_err();
    assert!(error.contains(oa::REFUSED), "{error}");
    let fresh = host.trust.hub.sign_person(&claims(&host.trust, &action));
    let error = host
        .client
        .collaboration_approval_attested(&console(), &approved, &fresh)
        .await
        .unwrap_err();
    assert!(error.to_string().contains(oa::REFUSED), "{error}");
    assert!(host.row(&approval_card.id).await.reply.is_none());
    // Nor is it a follow-up, or a follow-up one of these.
    let followup = input("s-1", "push the release branch");
    let signed = sign(&host.trust, &followup);
    let error = host.send(&action.encode(), &signed).await.unwrap_err();
    assert!(error.contains(oa::REFUSED), "{error}");
    let error = host
        .client
        .collaboration_followup_attested(&console(), &followup, &fresh)
        .await
        .unwrap_err();
    assert!(error.to_string().contains(oa::REFUSED), "{error}");

    // A question is never closed as if it were an FYI.
    let question = card(&host.mailbox, false, "s-1").await;
    let action = seen(&question);
    let signed = claims(&host.trust, &action);
    assert!(host.sign_and_send(&action, &signed).await.is_err());
    assert_eq!(host.row(&question).await.status, RequestStatus::Queued);
    host.end().await;
}

/// An external participant's card reads as an unknown id for a device.
#[tokio::test]
async fn a_device_never_reaches_an_external_participants_card() {
    let host = Host::start().await;
    for fyi in [true, false] {
        let id = card(&host.mailbox, fyi, "external:p1:e1").await;
        let generation = host.row(&id).await.generation();
        let action = if fyi {
            seen(&id)
        } else {
            outside(&id, generation, Some(1))
        };
        let device = by_device(claims(&host.trust, &action), "operate");
        let error = host.sign_and_send(&action, &device).await.unwrap_err();
        assert!(error.contains("request not found"), "{error}");
        let operator = claims(&host.trust, &action);
        assert!(host.sign_and_send(&action, &operator).await.is_ok());
    }
    host.end().await;
}

/// The relay's caller is in the audit, as for an approval.
#[cfg(unix)]
#[tokio::test]
async fn the_audit_names_the_pane_that_carried_the_attestation() {
    let pid = std::process::id();
    let mut pane = collaboration_test_pane("%7", "0");
    pane.pane_pid = pid;
    let host = Host::with_panes(vec![pane]).await;
    let action = seen(&card(&host.mailbox, true, "s-1").await);
    let signed = claims(&host.trust, &action);
    host.sign_and_send(&action, &signed).await.unwrap();
    let audited = host.audited().await;
    let entry = audited
        .iter()
        .find(|entry| entry.operation == CollaborationAuditOperation::DecisionSeen)
        .unwrap();
    // Under a shared Codex app-server a caller has no pane of its own.
    let borrowed = crate::adapters::proc_ancestry::under_shared_codex_app_server(pid);
    let expected = (!borrowed).then_some("%7");
    assert_eq!(entry.actor.observed_pane.as_deref(), expected);
    host.end().await;
}

#[derive(Clone, Default)]
struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One line for each refused request, with nothing the caller wrote.
#[tokio::test]
async fn a_refused_attestation_is_logged_in_fixed_words() {
    let host = Host::start().await;
    let action = seen("req_planted");
    let mut signed = claims(&host.trust, &action);
    signed.issuer_node = serde_json::from_value(serde_json::json!("planted\nline")).unwrap();
    let attestation = host.trust.hub.sign_person(&signed);
    // `tracing` caches whether a log line is wanted when it is first reached.
    // Reached first by a parallel test with no subscriber, it would stay off
    // here, so reach it before this subscriber exists: a new one refreshes it.
    host.send(&action.encode(), &attestation).await.unwrap_err();

    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    for _ in 0..2 {
        let error = host.send(&action.encode(), &attestation).await.unwrap_err();
        assert!(error.contains("does not trust hub"), "{error}");
    }
    host.end().await;
    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let refused: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("owner attestation refused"))
        .collect();
    assert_eq!(refused.len(), 2, "{log}");
    assert!(refused[0].contains("this host does not trust hub"), "{log}");
    for secret in ["planted", &attestation.payload, &attestation.sig] {
        assert!(!log.contains(secret), "{log}");
    }
}
