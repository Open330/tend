//! Best-effort feedback. Never deny a tool or replay its result.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Seek, Write},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Default, Deserialize, Serialize)]
struct State {
    session: String,
    last: u64,
    warned: Option<u64>,
    #[serde(default)]
    history_warned: Option<u64>,
    probes: u16,
    targets: Vec<String>,
    calls: u32,
    bytes: u64,
    digest: String,
    repeats: u32,
    last_id: String,
}

fn hash(s: &[u8]) -> String {
    format!("{:x}", Sha256::digest(s))
}

impl State {
    fn observe(&mut self, v: &Value, now: u64) -> Option<String> {
        let name = v["tool_name"].as_str()?;
        let id = v["tool_use_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| hash(s.as_bytes()))
            .unwrap_or_default();
        if !id.is_empty() && self.last_id == id {
            return None;
        }
        self.last_id = id;
        let input = &v["tool_input"];
        let cmd = input["command"]
            .as_str()
            .or(input["cmd"].as_str())
            .or(input["code"].as_str())
            .or(input.as_str())
            .unwrap_or("");
        let target = cmd
            .match_indices("tail -")
            .find_map(|(at, _)| {
                if cmd[..at].trim_end().ends_with('|') {
                    return None;
                }
                let mut parts = cmd[at + 6..].split_whitespace();
                let arg = parts.next()?;
                let count = if arg == "n" {
                    parts.next()?
                } else {
                    arg.trim_start_matches('n')
                };
                count.parse::<usize>().ok()?;
                let file = parts
                    .next()?
                    .split([';', '|', '&', '"', '\'', '`', ')'])
                    .next()?;
                (!file.is_empty() && !file.starts_with('-')).then(|| hash(file.as_bytes()))
            })
            .unwrap_or_default();
        self.targets.push(target.clone());
        if self.targets.len() > 12 {
            self.targets.remove(0);
        }
        let same_target =
            !target.is_empty() && self.targets.iter().filter(|x| **x == target).count() >= 6;
        let probe = (name == "write_stdin" && input["chars"].as_str() == Some(""))
            || (matches!(
                name,
                "Bash" | "exec" | "exec_command" | "shell" | "shell_command" | "functions.exec"
            ) && [
                "git status",
                "--status",
                "gh run view",
                "tend msg list",
                "write_stdin(",
                "sleep ",
            ]
            .iter()
            .any(|p| cmd.contains(p)));
        self.probes = ((self.probes << 1) | u16::from(probe)) & 4095;
        self.calls = self.calls.saturating_add(1);
        let result = &v["tool_response"];
        let size = if result.is_null() {
            0
        } else {
            serde_json::to_vec(result).ok()?.len()
        };
        self.bytes = self.bytes.saturating_add(size as u64);
        let key = if size > 8 && !input.is_null() {
            hash(&serde_json::to_vec(&(name, input, result)).ok()?)
        } else {
            String::new()
        };
        self.repeats = if !key.is_empty() && self.digest == key {
            self.repeats.saturating_add(1)
        } else {
            1
        };
        self.digest = key;
        if self.warned.is_some_and(|t| now.saturating_sub(t) < 1800) {
            return None;
        }
        let reason = if same_target || self.probes.count_ones() >= 10 {
            "Frequent status checks. Prefer a completion notification or one long wait and inspect only changes."
        } else if self.repeats >= 3 {
            "Three identical tool results. Reuse the observation while valid and check the underlying blocker before retrying."
        } else if self.calls >= 80
            && self.bytes >= 100_000
            && self
                .history_warned
                .is_none_or(|t| now.saturating_sub(t) >= 21600)
        {
            self.history_warned = Some(now);
            "Large tool history. Batch independent reads and filter output to relevant changes."
        } else {
            return None;
        };
        self.warned = Some(now);
        self.calls = 0;
        self.bytes = 0;
        self.probes = 0;
        Some(json!({"hookSpecificOutput":{"hookEventName":"PostToolUse","additionalContext":format!("Tend: {reason} Continue the task and preserve requested monitoring and required verification.")}}).to_string())
    }
}

pub(crate) fn feedback(provider: &str, event: &str, raw: &[u8]) -> Option<String> {
    if !matches!(event, "post_tool_use" | "user_prompt_submit") {
        return None;
    }
    let dir = dirs::home_dir()?.join(".local/share/tend/activity-v1");
    if !dir.is_dir() {
        return None;
    }
    let v: Value = serde_json::from_slice(raw).ok()?;
    let sid = v["session_id"].as_str().filter(|s| !s.is_empty())?;
    let session = hash(format!("{provider}/{sid}").as_bytes());
    // Fixed-size pool. A collision can lose a sample but never combines sessions.
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(&session[..3]))
        .ok()?;
    file.try_lock().ok()?;
    let mut buf = Vec::new();
    (&mut file).take(4096).read_to_end(&mut buf).ok()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let mut state: State = serde_json::from_slice(&buf).unwrap_or_default();
    if state.session != session || now.saturating_sub(state.last) > 1800 {
        state = State {
            session,
            ..State::default()
        };
    }
    let result = if event == "user_prompt_submit" {
        state = State {
            session: state.session,
            warned: state.warned,
            history_warned: state.history_warned,
            ..State::default()
        };
        None
    } else {
        state.observe(&v, now)
    };
    state.last = now;
    file.rewind().ok()?;
    file.set_len(0).ok()?;
    serde_json::to_writer(&mut file, &state).ok()?;
    file.flush().ok()?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn varying_probes() {
        let mut s = State::default();
        for n in 0..24 {
            let v = json!({"tool_name":"Bash","tool_input":{"command":format!("tail -{n} file")}});
            assert_eq!(s.observe(&v, n).is_some(), n == 5);
        }
    }
    #[test]
    fn duplicates() {
        let mut s = State::default();
        for n in 0..3 {
            let v = json!({"tool_name":"Read","tool_use_id":n.to_string(),"tool_input":{"path":"private"},"tool_response":"private response"});
            assert_eq!(s.observe(&v, n).is_some(), n == 2);
            assert!(s.observe(&v, n).is_none());
        }
        assert!(!serde_json::to_string(&s).unwrap().contains("private"));
    }
    #[test]
    fn filters_and_distinct_files() {
        let mut s = State::default();
        for n in 0..100 {
            for cmd in [
                format!("cargo test test{n} | tail -10"),
                format!("tail -n 20 log{n}"),
            ] {
                assert!(s
                    .observe(&json!({"tool_name":"exec","tool_input":{"code":cmd}}), n)
                    .is_none());
            }
        }
    }
    #[test]
    fn history_cooldown() {
        let mut s = State::default();
        for n in 0..200 {
            let v = json!({"tool_name":"Read","tool_input":n,"tool_response":"x".repeat(2000)});
            assert_eq!(s.observe(&v, 30 * n).is_some(), n == 79);
        }
    }
    #[test]
    fn volume_alone() {
        let mut s = State::default();
        for n in 0..500 {
            assert!(s
                .observe(
                    &json!({"tool_name":"exec","tool_input":n,"tool_response":n}),
                    n
                )
                .is_none());
        }
        assert!(s
            .observe(
                &json!({"tool_name":"Read","tool_response":"x".repeat(100000)}),
                501
            )
            .is_some());
    }
}
