//! How a bounded set of requests stand, read by exact id on one body-free
//! page.

use std::collections::{BTreeMap, BTreeSet};
use tend::collaboration::{CollaborationPage, CollaborationQuery, RequestStatus};
use tend::ipc::Client;

/// tendd filters a query by `request_ids`. One without it would ignore the
/// field and answer with unrelated rows, so nothing is sent to it.
const REQUEST_IDS_CAPABILITY: &str = "collaboration_request_ids_v1";
/// Most distinct ids one read takes.
pub(super) const MAX_IDS: usize = 100;

/// The status of each of `ids` the store has; an id missing from an `Ok` map
/// is not in the store. An answer that cannot prove that (an incomplete page
/// or rows nobody asked for) is an `Err`, as is asking for more than
/// [`MAX_IDS`] distinct ids. No ids means no request at all.
pub(in crate::review_cmd) async fn request_outcomes(
    client: &Client,
    ids: &[String],
) -> Result<BTreeMap<String, RequestStatus>, String> {
    let wanted: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    if wanted.is_empty() {
        return Ok(BTreeMap::new());
    }
    if wanted.len() > MAX_IDS {
        return Err(format!(
            "{} request ids asked for; one read takes at most {MAX_IDS}",
            wanted.len()
        ));
    }
    let query = CollaborationQuery {
        request_ids: Some(wanted.iter().map(|id| (*id).to_owned()).collect()),
        limit: Some(wanted.len()),
        ..CollaborationQuery::default()
    };
    // Checked on the query's own connection, whose `hello` is sent anyway.
    let client = client.requiring(REQUEST_IDS_CAPABILITY);
    let (page, _) = super::read_query(&client, &query).await?;
    statuses(&wanted, &page)
}

fn statuses(
    wanted: &BTreeSet<&str>,
    page: &CollaborationPage,
) -> Result<BTreeMap<String, RequestStatus>, String> {
    if page.has_more || page.total != page.requests.len() {
        return Err("tendd answered with an incomplete page of the requests asked for".into());
    }
    let mut found = BTreeMap::new();
    for request in &page.requests {
        if !wanted.contains(request.id.as_str()) {
            return Err("tendd answered with a request that was not asked for".into());
        }
        if found.insert(request.id.clone(), request.status).is_some() {
            return Err("tendd answered with the same request twice".into());
        }
    }
    Ok(found)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn row(id: &str, status: &str) -> Value {
        let participant = json!({
            "agent_kind": "claude_code", "agent_session_id": "s", "pane": "%7",
            "room": {"host": "tmux", "socket": "default", "window_id": "@1"},
            "state": "idle",
        });
        json!({
            "id": id, "from": participant, "to": participant, "kind": "review", "body": "",
            "expects_reply": true, "work_mode": "read_only", "status": status,
            "created_at": "2026-12-12T12:00:00Z",
        })
    }

    /// A page of `(id, status)` rows as tendd sends it.
    pub(in crate::review_cmd::backlog) fn page(rows: &[(&str, &str)], has_more: bool) -> Value {
        let requests: Vec<Value> = rows.iter().map(|(id, status)| row(id, status)).collect();
        json!({"total": requests.len(), "requests": requests, "has_more": has_more})
    }

    fn check(ids: &[&str], page: Value) -> Result<BTreeMap<String, RequestStatus>, String> {
        let page = serde_json::from_value(page).unwrap();
        statuses(&ids.iter().copied().collect(), &page)
    }

    #[test]
    fn a_complete_page_answers_and_leaves_missing_ids_out() {
        let answer = page(&[("b", "failed"), ("a", "queued")], false);
        let found = check(&["a", "b", "gone"], answer);
        assert_eq!(
            found.unwrap(),
            BTreeMap::from([
                ("a".to_owned(), RequestStatus::Queued),
                ("b".to_owned(), RequestStatus::Failed),
            ])
        );
    }

    #[test]
    fn an_answer_that_cannot_prove_absence_is_an_error() {
        let mut short = page(&[("a", "queued")], false);
        short["total"] = 2.into();
        let stray = page(&[("a", "queued"), ("x", "queued")], false);
        for (answer, why) in [
            (page(&[("a", "queued")], true), "incomplete"),
            (short, "incomplete"),
            (stray, "not asked for"),
            (page(&[("a", "queued"), ("a", "failed")], false), "twice"),
        ] {
            let error = check(&["a", "b"], answer).unwrap_err();
            assert!(error.contains(why), "{error}");
        }
    }

    #[tokio::test]
    async fn no_ids_and_too_many_ids_never_reach_tendd() {
        // Nothing listens here, so any connection would be an error.
        let client = Client::new("/nonexistent/tendd.sock".into());
        assert_eq!(request_outcomes(&client, &[]).await, Ok(BTreeMap::new()));
        let ids: Vec<String> = (0..=MAX_IDS).map(|n| format!("r{n}")).collect();
        let error = request_outcomes(&client, &ids).await.unwrap_err();
        assert!(error.contains("at most 100"), "{error}");
    }

    #[cfg(unix)]
    pub(in crate::review_cmd::backlog) type Log = std::sync::Arc<std::sync::Mutex<Vec<Value>>>;

    /// A tendd listing `capabilities` that answers every read with `page`,
    /// and the messages it received.
    #[cfg(unix)]
    pub(in crate::review_cmd::backlog) fn daemon(
        dir: &std::path::Path,
        capabilities: &[&str],
        page: Value,
    ) -> (Client, Log) {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
        let socket = dir.join("tendd.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let hello = json!({
            "ok": true, "capabilities": capabilities, "protocol": tend::event::PROTOCOL_VERSION,
        });
        let list = json!({
            "ok": true, "collaboration_page": page,
            "collaboration_scope": tend::collaboration::MailboxScope::All,
        });
        let log = Log::default();
        let received = log.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let message: Value = serde_json::from_str(&line).unwrap();
                    let answer = if message["kind"] == "hello" {
                        &hello
                    } else {
                        &list
                    };
                    received.lock().unwrap().push(message);
                    if writer
                        .write_all(format!("{answer}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        });
        (Client::new(socket), log)
    }

    #[cfg(unix)]
    pub(in crate::review_cmd::backlog) fn kinds(log: &Log) -> Vec<String> {
        let log = log.lock().unwrap();
        log.iter()
            .map(|message| message["kind"].as_str().unwrap().to_owned())
            .collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn many_ids_take_one_metadata_read_and_one_hello() {
        let dir = tempfile::tempdir().unwrap();
        let (client, log) = daemon(
            dir.path(),
            &[REQUEST_IDS_CAPABILITY],
            page(&[("r1", "completed")], false),
        );
        // Repeats do not count toward the bound.
        let ids: Vec<String> = (0..MAX_IDS * 2)
            .map(|n| format!("r{}", n % MAX_IDS))
            .collect();
        let found = request_outcomes(&client, &ids).await.unwrap();
        assert_eq!(
            found,
            BTreeMap::from([("r1".to_owned(), RequestStatus::Completed)])
        );
        assert_eq!(kinds(&log), ["hello", "collaboration_list"]);
        let log = log.lock().unwrap();
        assert_eq!(log[1]["metadata_only"], true);
        assert_eq!(log[1]["query"]["limit"], MAX_IDS);
        let sent = log[1]["query"]["request_ids"].as_array().unwrap();
        assert_eq!(sent.len(), MAX_IDS);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_tendd_without_the_filter_is_refused_before_any_read() {
        let dir = tempfile::tempdir().unwrap();
        let (client, log) = daemon(dir.path(), &[], page(&[("a", "queued")], false));
        let error = request_outcomes(&client, &["a".to_owned()])
            .await
            .unwrap_err();
        assert!(error.contains(REQUEST_IDS_CAPABILITY), "{error}");
        assert_eq!(kinds(&log), ["hello"]);
    }
}
