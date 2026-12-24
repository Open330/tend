//! `trusted_hubs_local_v1`: a host with no dashboard trusts and removes a
//! Fleet hub over its socket, with the person's one-time enrolment code; a
//! caller under an agent is refused whatever it sends.
use super::*;
use crate::owner_attestation::{self as oa, HubKey, TrustPaths};
use crate::trust_enrolment as enrol;

async fn serve(
    socket: &Path,
    paths: &TrustPaths,
) -> (broadcast::Sender<()>, tokio::task::JoinHandle<()>) {
    // Only the socket: no dashboard, no Fleet.
    let server =
        Server::new(socket.to_path_buf(), Store::shared()).with_owner_trust(Some(paths.clone()));
    let (stop, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(socket).await;
    (stop, serving)
}

fn code(paths: &TrustPaths) -> String {
    std::fs::read_to_string(enrol::code_path(paths))
        .unwrap()
        .trim()
        .to_owned()
}

fn request(seed: u8) -> oa::TrustedHubRequest {
    let key = HubKey::from_seed(seed).public_key();
    oa::TrustedHubRequest {
        node_id: crate::fleet::NodeId::generate().to_string(),
        fingerprint: oa::fingerprint(&key),
        public_key: key,
        label: Some("jiun-mini".into()),
        replace: false,
    }
}

fn add_json(hub: &oa::TrustedHubRequest, code: &str) -> serde_json::Value {
    serde_json::json!({
        "protocol": PROTOCOL_VERSION, "kind": "trusted_hub_add",
        "node_id": hub.node_id, "public_key": hub.public_key,
        "fingerprint": hub.fingerprint, "label": hub.label, "code": code,
    })
}

/// Not a person at this host: under an agent, or over SSH on macOS.
fn under_agent() -> bool {
    use crate::adapters::proc_ancestry::{caller_in_ancestry, Caller};
    caller_in_ancestry(std::process::id()) != Some(Caller::Person)
}

#[tokio::test]
async fn a_host_without_a_dashboard_trusts_a_hub_with_the_enrolment_code() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("trust.sock");
    let paths = TrustPaths::in_dir(dir.path(), dir.path().join("host-id"));
    enrol::ensure_code(&paths).unwrap();
    let (stop, serving) = serve(&socket, &paths).await;
    let client = Client::new(socket.clone());
    let hello = client.hello(Duration::from_secs(3)).await.unwrap();
    assert!(hello
        .capabilities
        .iter()
        .any(|c| c == oa::DAEMON_TRUST_LOCAL_CAPABILITY));

    // Listing is open and never carries the code.
    let first = code(&paths);
    let listing = client.trusted_hubs_list().await.unwrap();
    assert_eq!(listing["hubs"], serde_json::json!([]));
    assert_eq!(
        listing["code_path"],
        enrol::code_path(&paths).display().to_string()
    );
    assert!(!listing.to_string().contains(&first));

    let hub = request(21);
    // No code, or a wrong one: refused, nothing written, the code not shown.
    let missing = raw_call(
        &socket,
        &serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "trusted_hub_add",
            "node_id": hub.node_id, "public_key": hub.public_key,
            "fingerprint": hub.fingerprint}),
    )
    .await;
    assert_eq!(missing["ok"], false, "{missing}");
    let wrong = raw_call(&socket, &add_json(&hub, "0000-0000-0000")).await;
    assert_eq!(wrong["ok"], false, "{wrong}");
    assert!(!wrong.to_string().contains(&first));
    assert!(oa::TrustedHubs::load(&paths.trusted_hubs)
        .unwrap()
        .hubs
        .is_empty());

    if under_agent() {
        // tendd refuses a caller under an agent, or over SSH on macOS, which
        // this run is: even the right code changes nothing. The person's
        // path runs in CI.
        let refused = client.trusted_hub_add(&hub, &first).await.unwrap_err();
        let refused = refused.to_string();
        assert!(
            refused.contains("only the person") || refused.contains("could not tell"),
            "{refused}"
        );
        assert!(oa::TrustedHubs::load(&paths.trusted_hubs)
            .unwrap()
            .hubs
            .is_empty());
        assert_eq!(code(&paths), first, "a refused caller uses no code");
        eprintln!("skipped the person's enrolment: this test runs under an agent");
        stop.send(()).unwrap();
        serving.await.unwrap();
        return;
    }

    // A mismatched fingerprint is refused and leaves the code usable.
    let mut bad = hub.clone();
    bad.fingerprint = "0000-0000-0000-0000".into();
    let refused = client.trusted_hub_add(&bad, &first).await.unwrap_err();
    assert!(refused.to_string().contains("fingerprint"), "{refused}");
    assert!(oa::TrustedHubs::load(&paths.trusted_hubs)
        .unwrap()
        .hubs
        .is_empty());

    let added = client.trusted_hub_add(&hub, &first).await.unwrap();
    assert_eq!(added["hubs"][0]["node_id"], hub.node_id.as_str());
    assert_eq!(added["hubs"][0]["fingerprint"], hub.fingerprint.as_str());
    let trusted = oa::TrustedHubs::load(&paths.trusted_hubs).unwrap();
    assert_eq!(trusted.hubs[0].public_key, hub.public_key);
    let second = code(&paths);
    assert_ne!(second, first, "the used code is replaced");

    // Another key for the same hub needs --replace.
    let mut swap = request(22);
    swap.node_id.clone_from(&hub.node_id);
    let conflict = client.trusted_hub_add(&swap, &second).await.unwrap_err();
    assert!(conflict.to_string().contains("--replace"), "{conflict}");
    assert_eq!(code(&paths), second);

    let listing = client.trusted_hubs_list().await.unwrap();
    assert_eq!(listing["hubs"].as_array().unwrap().len(), 1);

    // The used code cannot remove it; the new one can.
    assert!(client
        .trusted_hub_remove(&hub.node_id, &first)
        .await
        .is_err());
    let removed = client
        .trusted_hub_remove(&hub.node_id, &second)
        .await
        .unwrap();
    assert_eq!(removed["hubs"], serde_json::json!([]));
    assert!(oa::TrustedHubs::load(&paths.trusted_hubs)
        .unwrap()
        .hubs
        .is_empty());
    let audit = std::fs::read_to_string(enrol::audit_path(&paths)).unwrap();
    assert!(audit.contains("fleet_hub_trusted") && audit.contains("fleet_hub_untrusted"));
    assert!(!audit.contains(&first) && !audit.contains(&second));

    stop.send(()).unwrap();
    serving.await.unwrap();
}

/// A process whose parent is an agent (`claude`) is refused even with the
/// right code: deterministic whoever runs the test.
#[cfg(unix)]
#[tokio::test]
async fn a_caller_under_an_agent_cannot_trust_a_hub_even_with_the_code() {
    use std::os::unix::fs::PermissionsExt as _;
    if std::process::Command::new("python3")
        .arg("-c")
        .arg("pass")
        .status()
        .map_or(true, |status| !status.success())
    {
        eprintln!("skipped: no python3 for the stand-in agent");
        return;
    }
    let dir = tempdir().unwrap();
    let socket = dir.path().join("trust.sock");
    let paths = TrustPaths::in_dir(dir.path(), dir.path().join("host-id"));
    enrol::ensure_code(&paths).unwrap();
    let (stop, serving) = serve(&socket, &paths).await;
    let first = code(&paths);
    let hub = request(23);

    // `claude` here is a shell script that runs the client as its child, so
    // the connecting process has an agent for a parent.
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agent = bin.join("claude");
    std::fs::write(
        &agent,
        "#!/bin/sh\npython3 -c 'import socket,sys\ns=socket.socket(socket.AF_UNIX)\ns.connect(sys.argv[1])\ns.sendall(sys.argv[2].encode()+b\"\\n\")\nprint(s.makefile().readline())' \"$1\" \"$2\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = tokio::process::Command::new(&agent)
        .arg(&socket)
        .arg(add_json(&hub, &first).to_string())
        .output()
        .await
        .unwrap();
    let response: serde_json::Value =
        serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null);
    assert_eq!(response["ok"], false, "{response}");
    assert!(
        response["error"]
            .as_str()
            .is_some_and(|e| e.contains("only the person")),
        "{response}"
    );
    assert!(oa::TrustedHubs::load(&paths.trusted_hubs)
        .unwrap()
        .hubs
        .is_empty());
    assert_eq!(code(&paths), first);

    stop.send(()).unwrap();
    serving.await.unwrap();
}

#[test]
fn the_enrolment_code_never_appears_in_a_requests_debug() {
    let hub = request(24);
    let request: crate::ipc::protocol::Request =
        serde_json::from_value(add_json(&hub, "K7QM-3XRD-ZZ00")).unwrap();
    let shown = format!("{request:?}");
    assert!(
        shown.contains("TrustedHubAdd") && shown.contains("<redacted>"),
        "{shown}"
    );
    assert!(!shown.contains("K7QM"), "{shown}");
    let removal: crate::ipc::protocol::Request = serde_json::from_value(serde_json::json!({
        "protocol": PROTOCOL_VERSION, "kind": "trusted_hub_remove",
        "node_id": hub.node_id, "code": "K7QM-3XRD-ZZ00"}))
    .unwrap();
    assert!(!format!("{removal:?}").contains("K7QM"));
}
