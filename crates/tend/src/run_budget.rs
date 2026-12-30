//! Opt-in local admission control for native agent launches and Claude print mode.
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    sdk_hour: u32,
    sdk_workspace_hour: u32,
    spawn_hour: u32,
    spawn_session_day: u32,
}

fn candidate(provider: &str, event: &str, entry: &str, input: &Value) -> Option<&'static str> {
    match (
        provider,
        event,
        entry,
        input["tool_name"].as_str().unwrap_or(""),
    ) {
        ("claude", "user_prompt_submit", "sdk-cli" | "sdk-py" | "sdk-ts", _) => Some("sdk"),
        ("claude", "pre_tool_use", _, "Agent" | "Task")
        | ("codex", "pre_tool_use", _, "spawn_agent" | "Agent") => Some("spawn"),
        _ => None,
    }
}

fn reserve(
    dir: &Path,
    kind: &str,
    scope: &str,
    now: i64,
) -> Result<bool, Box<dyn std::error::Error>> {
    let config = dir.join("run-budget.json");
    if !config.try_exists()? {
        return Ok(true);
    }
    let limits: Limits = serde_json::from_slice(&std::fs::read(config)?)?;
    let (hour, scoped, window) = if kind == "sdk" {
        (limits.sdk_hour, limits.sdk_workspace_hour, 3600)
    } else {
        (limits.spawn_hour, limits.spawn_session_day, 86400)
    };
    let key = Sha256::digest(scope.as_bytes()).to_vec();
    let mut db = Connection::open(dir.join("run-budget.sqlite"))?;
    db.busy_timeout(Duration::from_millis(1500))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS launches(
        stamp INTEGER,kind TEXT,scope BLOB,allowed INTEGER,n INTEGER,
        PRIMARY KEY(stamp,kind,scope,allowed)) WITHOUT ROWID;",
    )?;
    tx.execute("DELETE FROM launches WHERE stamp<=?1", [now - 7 * 86400])?;
    let (total, local): (u64, u64) = tx.query_row(
        "SELECT coalesce(sum(n) FILTER(WHERE stamp>?1),0),
                coalesce(sum(n) FILTER(WHERE scope=?2),0)
         FROM launches WHERE stamp>?3 AND kind=?4 AND allowed=1",
        params![now - 3600, key, now - window, kind],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let ok = total < u64::from(hour) && local < u64::from(scoped);
    tx.execute(
        "INSERT INTO launches VALUES(?1,?2,?3,?4,1)
        ON CONFLICT DO UPDATE SET n=n+1",
        params![now, kind, key, ok],
    )?;
    tx.commit()?;
    Ok(ok)
}

/// Returns provider-specific hook output only on denial. No prompt or tool input is persisted.
pub fn denial(provider: &str, event: &str, raw: &[u8]) -> Option<Value> {
    if !matches!(event, "pre_tool_use" | "user_prompt_submit") {
        return None;
    }
    let input: Value = serde_json::from_slice(raw).ok()?;
    let entry = std::env::var("CLAUDE_CODE_ENTRYPOINT").unwrap_or_default();
    let kind = candidate(provider, event, &entry, &input)?;
    let field = if kind == "sdk" { "cwd" } else { "session_id" };
    let scope = input[field].as_str().unwrap_or("");
    let dir = dirs::home_dir()?.join(".local/share/tend");
    let reason = match reserve(
        &dir,
        kind,
        scope,
        time::OffsetDateTime::now_utc().unix_timestamp(),
    ) {
        Ok(true) => return None,
        Ok(false) => "Tend launch budget exhausted. Do not retry. Reuse existing work.",
        Err(e) => {
            eprintln!("Tend budget error: {e}");
            "Tend cannot verify the launch budget. Check run-budget.json and SQLite. Do not retry."
        }
    };
    Some(if kind == "sdk" {
        json!({"decision":"block","reason":reason})
    } else {
        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}})
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_launches() {
        let check = |p, e, t, a| candidate(p, e, t, &json!({"tool_name":a}));
        assert_eq!(
            check("claude", "user_prompt_submit", "sdk-cli", ""),
            Some("sdk")
        );
        assert_eq!(check("claude", "user_prompt_submit", "cli", ""), None);
        for (p, a) in [
            ("codex", "spawn_agent"),
            ("codex", "Agent"),
            ("claude", "Task"),
            ("claude", "Agent"),
        ] {
            assert_eq!(check(p, "pre_tool_use", "", a), Some("spawn"));
            assert_eq!(check(p, "post_tool_use", "", a), None);
        }
        assert_eq!(check("codex", "pre_tool_use", "", "wait_agent"), None);
    }
    #[test]
    fn atomic_windows() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        assert!(reserve(p, "sdk", "a", 0).unwrap());
        std::fs::write(
            p.join("run-budget.json"),
            r#"{"sdk_hour":2,"sdk_workspace_hour":1,"spawn_hour":10,"spawn_session_day":2}"#,
        )
        .unwrap();
        assert!(reserve(p, "sdk", "a", 0).unwrap());
        assert!(!reserve(p, "sdk", "a", 1).unwrap());
        assert!(reserve(p, "sdk", "b", 2).unwrap());
        assert!(!reserve(p, "sdk", "c", 3).unwrap());
        assert!(reserve(p, "sdk", "a", 3600).unwrap());
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..10)
                .map(|_| s.spawn(|| reserve(p, "spawn", "a", 0).unwrap()))
                .collect();
            assert_eq!(
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap())
                    .filter(|v| *v)
                    .count(),
                2
            );
        });
        assert!(!reserve(p, "spawn", "a", 3600).unwrap());
        assert!(reserve(p, "spawn", "a", 86400).unwrap());
    }
}
