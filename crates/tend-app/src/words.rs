//! What the app itself says (tray, toasts, message box), in English and
//! Korean, as Home in its window and Tend for Mac say it. The log stays
//! English.

/// The person's display language; anything not Korean reads English, as on
/// the Home page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Ko,
}

impl Lang {
    /// From a language tag such as `ko-KR`.
    #[must_use]
    pub fn of(tag: &str) -> Self {
        let primary = tag.split(['-', '_']).next().unwrap_or("");
        if primary.eq_ignore_ascii_case("ko") {
            Self::Ko
        } else {
            Self::En
        }
    }

    fn pick(self, en: &'static str, ko: &'static str) -> &'static str {
        match self {
            Self::En => en,
            Self::Ko => ko,
        }
    }

    pub fn open_home(self) -> &'static str {
        self.pick("Open Home", "홈 열기")
    }

    pub fn notifications(self) -> &'static str {
        self.pick("Notifications", "알림")
    }

    pub fn start_with_windows(self) -> &'static str {
        self.pick("Start with Windows", "Windows 시작 시 실행")
    }

    pub fn start_tendd(self) -> &'static str {
        self.pick("Start tendd", "tendd 시작")
    }

    pub fn quit(self) -> &'static str {
        self.pick("Quit Tend", "Tend 종료")
    }

    pub fn question(self) -> &'static str {
        self.pick("An agent asks you", "에이전트가 답을 기다립니다")
    }

    pub fn review(self) -> &'static str {
        self.pick("A result to review", "검토할 결과가 있습니다")
    }

    pub fn waiting(self) -> &'static str {
        self.pick("An agent is waiting", "에이전트가 기다리고 있습니다")
    }

    pub fn open_to_answer(self) -> &'static str {
        self.pick(
            "Open Home to answer and decide.",
            "홈을 열어 답하거나 결정하세요.",
        )
    }

    #[must_use]
    pub fn need_you(self, count: usize) -> String {
        match (self, count) {
            (Self::En, 0) => "nothing needs you".to_owned(),
            (Self::En, 1) => "1 thing needs you".to_owned(),
            (Self::En, n) => format!("{n} things need you"),
            (Self::Ko, 0) => "확인할 항목 없음".to_owned(),
            (Self::Ko, n) => format!("확인할 항목 {n}개"),
        }
    }

    /// The hosts the queue could not cover (`host: why`). The reason is the
    /// daemon's English, so Korean names the hosts only.
    #[must_use]
    pub fn unreachable(self, hosts: &[String]) -> String {
        match self {
            Self::En => format!("{} unreachable", hosts.join(", ")),
            Self::Ko => {
                let mut names: Vec<&str> = hosts
                    .iter()
                    .map(|host| host.split(": ").next().unwrap_or(host))
                    .collect();
                names.dedup();
                format!("연결 안 됨: {}", names.join(", "))
            }
        }
    }

    #[must_use]
    pub fn home_did_not_open(self, why: &str) -> String {
        match self {
            Self::En => format!("Home did not open: {why}"),
            Self::Ko => format!("홈을 열지 못했습니다. {}", self.problem(why)),
        }
    }

    /// A settings or connection problem, which the code and the log carry in
    /// English. One not listed here is shown as it is.
    #[must_use]
    pub fn problem(self, english: &str) -> String {
        if self == Self::En {
            return english.to_owned();
        }
        PROBLEMS
            .iter()
            .find_map(|(start, ko, detail)| {
                let rest = english.strip_prefix(start)?;
                Some(if *detail {
                    format!("{ko}: {}", rest.trim_start_matches([':', ' ']))
                } else {
                    (*ko).to_owned()
                })
            })
            .unwrap_or_else(|| english.to_owned())
    }
}

/// How a problem starts, in Korean, and whether what follows is shown too.
const PROBLEMS: [(&str, &str, bool); 12] = [
    ("tendd is not running", "tendd가 실행 중이 아닙니다", false),
    ("the dashboard is off", "대시보드가 꺼져 있습니다. `tend init --component dashboard`를 실행한 뒤 `tend daemon restart`를 실행하세요", false),
    ("the dashboard runs without authentication", "대시보드가 인증 없이 실행됩니다(auth = \"none\"). auth = \"token\"과 토큰을 설정하세요", false),
    ("the dashboard has no token", "대시보드 토큰이 없습니다. `tend init --component dashboard`를 실행하거나 [dashboard] token을 설정하세요", false),
    ("the dashboard token is shorter", "대시보드 토큰이 너무 짧습니다. `tend init --component dashboard`로 새로 만드세요", false),
    ("no node id at", "아직 노드 ID가 없습니다. tendd를 한 번 시작하세요(`tend daemon start`)", false),
    ("cannot read", "파일을 읽을 수 없습니다", true),
    ("[dashboard] bind", "앱은 이 컴퓨터의 대시보드에만 연결합니다. [dashboard] bind를 확인하세요", true),
    ("the dashboard does not answer", "대시보드가 응답하지 않습니다", true),
    ("the server on the dashboard address is not tendd", "대시보드 주소의 서버가 tendd가 아닙니다", true),
    ("unexpected answer from the dashboard", "대시보드가 예상하지 못한 응답을 보냈습니다", true),
    ("dashboard connection failed", "대시보드 연결에 실패했습니다", true),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ClientError;
    use crate::settings::SettingsError;

    #[test]
    fn only_korean_reads_korean() {
        for tag in ["ko", "ko-KR", "KO_kr"] {
            assert_eq!(Lang::of(tag), Lang::Ko, "{tag}");
        }
        for tag in ["en-US", "", "kok-IN", "ja"] {
            assert_eq!(Lang::of(tag), Lang::En, "{tag}");
        }
    }

    /// Every problem the app can show has a Korean sentence: a reworded
    /// English one fails here instead of showing up untranslated.
    #[test]
    fn every_problem_has_a_korean_sentence() {
        let io = || std::io::Error::other("os says no");
        let problems = [
            SettingsError::Unreadable {
                path: "config.toml".into(),
                error: "denied".into(),
            }
            .to_string(),
            SettingsError::Disabled.to_string(),
            SettingsError::AuthOff.to_string(),
            SettingsError::NoToken.to_string(),
            SettingsError::WeakToken.to_string(),
            SettingsError::NoNode("host-id".into()).to_string(),
            SettingsError::BadBind("x".into()).to_string(),
            SettingsError::NotLoopback("0.0.0.0:1".into()).to_string(),
            ClientError::Unreachable(io()).to_string(),
            ClientError::NotTendd("no proof".into()).to_string(),
            ClientError::Protocol("short".into()).to_string(),
            ClientError::Io(io()).to_string(),
            crate::poller::NOT_RUNNING.to_owned(),
        ];
        for problem in problems {
            let shown = Lang::Ko.problem(&problem);
            assert!(
                shown.starts_with(|c: char| !c.is_ascii()) || shown.starts_with("tendd가"),
                "{problem} => {shown}"
            );
            assert_eq!(Lang::En.problem(&problem), problem);
        }
        assert_eq!(
            Lang::Ko.problem("cannot read config.toml: denied"),
            "파일을 읽을 수 없습니다: config.toml: denied"
        );
        assert_eq!(Lang::Ko.problem("something new"), "something new");
    }

    #[test]
    fn a_count_and_the_hosts_not_reached() {
        let hosts = ["mini: host is offline".to_owned(), "mini: queue".to_owned()];
        assert_eq!(Lang::Ko.need_you(0), "확인할 항목 없음");
        assert_eq!(Lang::Ko.need_you(2), "확인할 항목 2개");
        assert_eq!(Lang::En.need_you(1), "1 thing needs you");
        assert_eq!(Lang::Ko.unreachable(&hosts), "연결 안 됨: mini");
    }
}
