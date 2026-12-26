//! What a text question to an external participant may not contain when it is
//! to go out without the owner reading it first.
//!
//! The check only ever takes a send away from the automatic route: a finding
//! means "ask the owner", never "refused", so every pattern here prefers a
//! needless question to a missed one. It cannot recognise everything that is
//! private. A person's name, a customer's story or an unreleased plan in
//! plain words passes ([`LIMITS`]), which is why the automatic route stays
//! off until the owner turns it on for one participant.
use regex::Regex;
use std::{borrow::Cow, collections::BTreeSet, sync::LazyLock};

/// Told to the owner wherever the automatic route is turned on.
pub const LIMITS: &str = "This check looks for known shapes: keys and passwords, email \
    addresses, phone numbers, links, local paths and internal addresses. It cannot tell \
    that a name, a customer's story or an unreleased plan written in plain words is private.";

/// The longest text that may go out unread.
pub const MAX_BYTES: usize = 12 * 1024;

/// Why a text needs the owner. It names the kind only: the matched text is
/// never repeated, so a finding can be logged and shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Finding {
    Secret,
    Email,
    PhoneOrIdNumber,
    LocalPath,
    InternalAddress,
    Link,
    CodeExcerpt,
    /// A long opaque run: a key, a hash or encoded data.
    OpaqueValue,
    /// Invisible, direction-changing or look-alike characters.
    HiddenCharacters,
    /// A name the owner's machine is known by.
    PrivateName,
    TooLong,
}

impl Finding {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Secret => "a password, key or token",
            Self::Email => "an email address or account",
            Self::PhoneOrIdNumber => "a phone, card or ID number",
            Self::LocalPath => "a path on this computer",
            Self::InternalAddress => "an internal address",
            Self::Link => "a link or site address",
            Self::CodeExcerpt => "code or a diff",
            Self::OpaqueValue => "a long code that may be a key or encoded data",
            Self::HiddenCharacters => "invisible or look-alike characters",
            Self::PrivateName => "the name of an account or computer of yours",
            Self::TooLong => "more text than may go out unread",
        }
    }
}

// `\b` is read as an ASCII word boundary: a Korean particle may follow an
// address or a key with no space, and Hangul is a letter to a Unicode `\b`.
macro_rules! pattern {
    ($name:ident, $regex:expr) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&$regex.replace(r"\b", r"(?-u:\b)")).unwrap());
    };
}

const PASSWORD: &str = r"(?:pass(?:word|code|wd|phrase)|\bpwd|\bpw\b|\botp|\bpin|secret|credential|api[ _-]?key|(?:access|private)[ _-]?key|비밀\s?번호|비번|암호|패스워드|시크릿|인증\s?(?:번호|코드|키)|(?:API|접근|비밀|개인)\s?키)s?";
/// Before a value: quotes, brackets, marks or a line break.
const OPEN: &str = r#"[\s"'`*_(\[]"#;
// The name and its value, with "is", a colon or the like between them; the
// name and then a word with a digit in it; or, for a password, a word that
// mixes letters and digits, or four digits, a few words later.
pattern!(
    SECRET_WORD,
    format!(
        r#"(?i)(?:{PASSWORD}|tokens?|토큰)[\s"'`*_)\]]*(?:(?:[:=→]|->|-\s|\bis\b|\bwas\b){OPEN}*[^\s"'`*_(\[]|(?:은|는|이|가|을|를){OPEN}*[a-z0-9]|{OPEN}\S*\p{{Nd}})|{PASSWORD}(?:(?:은|는|이|가)\s*\S|(?:[^\S\n]+\S+){{0,4}}[^\S\n]+\S*(?:[a-z]\d|\d[a-z]|\d{{4}}))"#
    )
);
pattern!(
    SECRET_SHAPE,
    r"-----BEGIN|\beyJ[A-Za-z0-9_-]{8,}|\bAIza[A-Za-z0-9_-]{10,}|\bglpat-|\b(?:sk|pk|rk)_(?:live|test)_|\b(?:AKIA|ASIA)[A-Z0-9]{12,}|\bssh-(?:rsa|ed25519)\b"
);
// `user@host` too, so an account on an internal machine is caught.
pattern!(
    EMAIL,
    r"(?i)[\p{L}\p{N}._%+-](?:@\s?|\s@\s)[\p{L}\p{N}]|\S\s*[\[(]\s*at\s*[\])]\s*\S|\bat\s+\S+\s+dot\s+\S|골뱅이"
);
pattern!(
    DIGIT_RUN,
    r"\+?\p{Nd}(?:[\p{Nd}\s().+/·~_-]|,\p{Nd}){5,}\p{Nd}"
);
pattern!(
    SHORT_PHONE,
    r"(?:^|\P{Nd})\p{Nd}{3}[-. _]\p{Nd}{4}(?:\P{Nd}|$)"
);
// A number that starts with 0 the way a phone number does, however its
// parts are set apart.
pattern!(
    PHONE,
    r"(?:^|\P{Nd})0\p{Nd}{1,2}\P{Nd}{1,3}\p{Nd}{3,4}\P{Nd}{1,3}\p{Nd}{4}(?:\P{Nd}|$)"
);
// Long runs of digits that are no such number: 10,000,000 and 2024-2026.
pattern!(
    AMOUNT,
    r"^\s*(?:[1-9]\d{0,2}(?:,\d{3})+|(?:19|20)\d\d\s?[-~]\s?(?:19|20)\d\d)\s*$"
);
pattern!(
    DATE,
    r"^\s*(?:19|20)\d\d([-./])\d\d?([-./])\d\d?(?:\s+\d\d?)?\s*$"
);
pattern!(
    LOCAL_PATH,
    r"(?i)(?:^|[^\p{L}\p{N}.])(?:~[\p{L}\p{N}._-]*/|/[\p{L}\p{N}._-]+/[\p{L}\p{N}._-])|[가-힣]/[a-z0-9._-]+/[a-z0-9._-]|/(?:users|home|root|private|volumes|var|tmp)/|\$\{?home\b|%userprofile%|\b[a-z]:[\\/]|\\\\[\p{L}\p{N}]|\\users\\"
);
pattern!(
    INTERNAL,
    r"(?i)\blocalhost\b|\b[a-z][a-z0-9-]*:\d{4,5}\b|[\p{L}\p{N}-]+\.(?:local|localdomain|internal|intranet|corp|lan|home|arpa|test|ts\.net|svc)\b|\b\d{1,3}(?:\.\d{1,3}){3}\b|(?:^|[^0-9a-z:])(?:[0-9a-f]{1,4}:){3,}[0-9a-f:]*|(?:^|[^0-9a-z:])(?:[0-9a-f]{1,4}(?::[0-9a-f]{1,4})*)?::[0-9a-f]{1,4}(?:[^0-9a-z]|$)"
);
pattern!(
    LINK,
    r"(?i)\b[a-z][a-z0-9+.-]*:/{1,2}\S|\bwww\.|\b(?:mailto|tel|data|file):\S|[\p{L}\p{N}-]+(?:\.[\p{L}\p{N}-]+)+(?::\d+)?/\S|[\p{L}\p{N}-]+\.(?:com|net|org|io|dev|ai|app|kr|co|me|cloud|sh|xyz|site|page|gg|jp|us|uk|eu|info|biz|wiki|tech|store|online|blog|link|live|cc|tv|ly|de|fr|cn|tw|ca|gov|edu)\b|[\p{L}\p{N}-]\.한국"
);
pattern!(
    CODE,
    r"(?m)```|~~~|^diff --git |^@@ -\d|^(?:\+\+\+|---) [ab]/"
);
pattern!(OPAQUE, r"[A-Za-z0-9_+/=-]{20,}");
pattern!(
    ENCODED,
    r"(?i)(?:%[0-9a-f]{2}){2,}|&#x?[0-9a-f]+;|\\u\{?[0-9a-f]{4}|\\x[0-9a-f]{2}|(?:\b[0-9a-f]{2}[\s:]){7,}"
);
pattern!(
    MIXED_SCRIPT,
    r"\p{Latin}[\p{Cyrillic}\p{Greek}\p{Armenian}\p{Cherokee}]|[\p{Cyrillic}\p{Greek}\p{Armenian}\p{Cherokee}]\p{Latin}"
);
// Letters spelled in pieces (Hangul jamo, combining accents), or carrying a
// variation selector: they look like the whole letter and match nothing here.
// The selector after a symbol is an ordinary emoji.
pattern!(
    IN_PIECES,
    r"[\u{1100}-\u{11ff}\u{a960}-\u{a97f}\u{d7b0}-\u{d7ff}\u{300}-\u{36f}\u{fe00}-\u{fe0e}]|[\p{L}\p{N}\p{P}]\u{fe0f}"
);

/// Read full-width ASCII and look-alike punctuation as what they look like,
/// and a raised or lowered digit as some digit.
fn folded(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .map(|c| match c {
                '\u{ff01}'..='\u{ff5e}' => char::from_u32(u32::from(c) - 0xfee0).unwrap_or(c),
                '\u{3002}' | '\u{ff61}' | '\u{2024}' => '.',
                '\u{fe6b}' => '@',
                '\u{b9}'
                | '\u{b2}'
                | '\u{b3}'
                | '\u{2070}'..='\u{2079}'
                | '\u{2080}'..='\u{2089}' => '0',
                '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{fe63}' => '-',
                '\u{2044}' | '\u{2215}' | '\u{29f8}' => '/',
                '\u{2236}' | '\u{a789}' => ':',
                c if c.is_whitespace() && c != '\n' => ' ',
                c => c,
            })
            .collect(),
    )
}

/// Characters a reader does not see, or that stand in for ordinary letters.
fn hidden(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || matches!(c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{250}'..='\u{2af}' | '\u{1d00}'..='\u{1dbf}' | '\u{a720}'..='\u{a7ff}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffd}' | '\u{e000}'..='\u{f8ff}' | '\u{2460}'..='\u{24ff}'
            | '\u{1d400}'..='\u{1d7ff}' | '\u{1f100}'..='\u{1f1ff}' | '\u{e0000}'..='\u{10ffff}')
}

/// Whether `term` stands in `text` (both lower case). A short one must stand
/// alone, or it would match inside ordinary words.
fn names(text: &str, term: &str) -> bool {
    let letter = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    !term.is_empty()
        && text.match_indices(term).any(|(at, _)| {
            term.chars().count() >= 5
                || !(letter(text[..at].chars().next_back())
                    || letter(text[at + term.len()..].chars().next()))
        })
}

/// Everything in `text` that needs the owner; empty when it may go out
/// unread. `private_names` are the account and computer names this host
/// knows. Pass the text exactly as the participant would receive it.
#[must_use]
pub fn check(text: &str, private_names: &[String]) -> BTreeSet<Finding> {
    let mut found = BTreeSet::new();
    if text.len() > MAX_BYTES {
        found.insert(Finding::TooLong);
        return found;
    }
    if text.chars().any(hidden) || MIXED_SCRIPT.is_match(text) || IN_PIECES.is_match(text) {
        found.insert(Finding::HiddenCharacters);
    }
    let text = folded(text);
    let text = text.as_ref();
    if crate::agent_records::redact(text) != text
        || SECRET_WORD.is_match(text)
        || SECRET_SHAPE.is_match(text)
    {
        found.insert(Finding::Secret);
    }
    for (pattern, finding) in [
        (&EMAIL, Finding::Email),
        (&LOCAL_PATH, Finding::LocalPath),
        (&INTERNAL, Finding::InternalAddress),
        (&LINK, Finding::Link),
        (&CODE, Finding::CodeExcerpt),
        (&ENCODED, Finding::OpaqueValue),
    ] {
        if pattern.is_match(text) {
            found.insert(finding);
        }
    }
    let numbers = DIGIT_RUN.find_iter(text).any(|run| {
        run.as_str().chars().filter(|c| c.is_numeric()).count() >= 8
            && !DATE.is_match(run.as_str())
            && !AMOUNT.is_match(run.as_str())
    });
    if numbers || SHORT_PHONE.is_match(text) || PHONE.is_match(text) {
        found.insert(Finding::PhoneOrIdNumber);
    }
    // A long run with a digit in it, or longer than any word.
    let opaque = OPAQUE
        .find_iter(text)
        .any(|run| run.len() >= 40 || run.as_str().bytes().any(|b| b.is_ascii_digit()));
    if opaque {
        found.insert(Finding::OpaqueValue);
    }
    let lower = text.to_lowercase();
    if private_names
        .iter()
        .any(|name| names(&lower, name.trim().to_lowercase().as_str()))
    {
        found.insert(Finding::PrivateName);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<Finding> {
        check(text, &["alice".into(), "kim".into(), "alice-mini".into()])
            .into_iter()
            .collect()
    }

    #[test]
    fn plain_questions_pass() {
        for text in [
            "",
            "Which of these two retry designs is simpler to reason about, and why?",
            "재시도를 큐에 넣는 방식과 바로 다시 보내는 방식 중 무엇이 더 단순한가요?\n이유를 세 줄로 적어 주세요.",
            "Compare SQLite WAL with rollback journaling for 3 writers and 20 readers.",
            "Version 0.10.90 shipped on 2026-12-27. Is a weekly cadence too fast?",
            "We saw 1,204 requests over 30 days and/or 12% retries; 95% took under 2.5 s.",
            "Should a token bucket or a leaky bucket limit this? Is password-less login simpler?",
            "Ask @reviewer whether the timeout (30s) suits a kimono shop 😀",
            "10:30부터 11:45까지 3번 시도했습니다.",
            "비밀번호 없이 로그인하는 방식과 토큰을 갱신하는 방식을 비교해 주세요.",
            "재시도 간격은 30, 60, 90, 120초입니다. 및/또는/혹은 다른 값이 나을까요?",
            "Which tokens should expire first, and is Node.js fine for this? Use a 2:1 ratio.",
            "토큰이 만료되면 어디에서 갱신하나요? 토큰은 어디에 저장하나요?",
            "Is std::fs or std::collections::HashMap the better example?",
            "10,000,000 rows in 2024-2026, 100~1000명씩 나누면 될까요?",
            "Would a password manager or passkeys suit 30 people better?",
            "이 경고 ⚠️ 가 ❤️ 보다 눈에 띄나요?",
        ] {
            assert_eq!(kinds(text), [], "{text}");
        }
    }

    #[test]
    fn each_kind_asks_the_owner() {
        use Finding::*;
        for (text, finding) in [
            ("password: hunter2", Secret),
            ("the password is hunter2", Secret),
            ("비밀번호는 hunter2 입니다", Secret),
            ("인증번호 = 1234", Secret),
            ("API_KEY=abc", Secret),
            ("the password is\nhunter2", Secret),
            ("비밀번호는\nhunter2", Secret),
            ("password hunter2", Secret),
            ("비밀번호 hunter2", Secret),
            ("비밀번호를 hunter로 설정", Secret),
            ("pw: hunter", Secret),
            ("passwords: hunter", Secret),
            ("credentials: admin/hunter", Secret),
            ("**password**: hunter", Secret),
            (r#""passcode": "hunter""#, Secret),
            ("password was hunter", Secret),
            ("password - hunter", Secret),
            ("password → hunter", Secret),
            ("password for prod is hunter2", Secret),
            ("비밀번호 값은 hunter2", Secret),
            ("아이디/비번 admin hunter2", Secret),
            ("OTP 번호 123456", Secret),
            ("비밀번호는 호랑이", Secret),
            ("토큰은 abcdef", Secret),
            ("Authorization: Bearer abc.def", Secret),
            ("-----BEGIN OPENSSH PRIVATE KEY-----", Secret),
            ("ｐａｓｓｗｏｒｄ： hunter2", Secret),
            ("write to someone@example.com", Email),
            ("write to someone＠example．com", Email),
            ("ssh deploy@build", Email),
            ("someone @ example", Email),
            ("someone (at) example", Email),
            ("someone at example dot com", Email),
            ("메일은 someone@example.com으로", Email),
            ("someone 골뱅이 example 점 com", Email),
            ("call 010-1234-5678", PhoneOrIdNumber),
            ("call +82 10 1234 5678", PhoneOrIdNumber),
            ("call (02) 1234.5678", PhoneOrIdNumber),
            ("call 010–1234–5678", PhoneOrIdNumber),
            ("900101-1234567", PhoneOrIdNumber),
            ("call 555-1234", PhoneOrIdNumber),
            ("010,1234,5678", PhoneOrIdNumber),
            ("010, 1234, 5678", PhoneOrIdNumber),
            ("010~1234~5678", PhoneOrIdNumber),
            ("010_1234_5678로", PhoneOrIdNumber),
            ("⁰¹⁰¹²³⁴⁵⁶⁷⁸", PhoneOrIdNumber),
            ("4111 1111 1111 1111", PhoneOrIdNumber),
            ("010 2026-12-27", PhoneOrIdNumber),
        ] {
            assert!(kinds(text).contains(&finding), "{text}: {:?}", kinds(text));
        }
    }

    #[test]
    fn places_code_and_odd_characters_ask_the_owner() {
        use Finding::*;
        for (text, finding) in [
            ("see /Users/someone/notes", LocalPath),
            ("see ~/notes", LocalPath),
            ("see ~someone/notes", LocalPath),
            ("path=/opt/tool/bin", LocalPath),
            ("see $HOME", LocalPath),
            (r"C:\work\plan", LocalPath),
            ("경로는/home/someone/a", LocalPath),
            ("경로는/opt/tool/bin에", LocalPath),
            ("curl localhost", InternalAddress),
            ("서버는 localhost에서 돕니다", InternalAddress),
            ("build-box.local에서", InternalAddress),
            ("db.prod.internal은 느립니다", InternalAddress),
            ("10.0.0.5에 접속", InternalAddress),
            ("주소는10.0.0.5", InternalAddress),
            ("postgres:5432에 접속", InternalAddress),
            ("on build-box.local now", InternalAddress),
            ("at 192.168.0.12", InternalAddress),
            ("at fe80::1", InternalAddress),
            ("주소는fe80::1ff:fe23에", InternalAddress),
            ("on ::1", InternalAddress),
            ("db.prod.internal", InternalAddress),
            ("https://example.com/a", Link),
            ("docs at example.com", Link),
            ("example.wiki/private-page", Link),
            ("wiki.example.한국/page", Link),
            ("notes on example.wiki", Link),
            ("example.com에서 보세요", Link),
            ("문서는www.example", Link),
            ("예시.한국에서", Link),
            ("```\nlet x = 1;\n```", CodeExcerpt),
            ("@@ -1,2 +1,3 @@", CodeExcerpt),
            ("4059b1858f6f3ce768486c61e8a86f130c05b94a", OpaqueValue),
            ("aGVsbG8gd29ybGQgMTIzNDU2", OpaqueValue),
            ("%70%61%73%73", OpaqueValue),
            ("68 65 6c 6c 6f 20 77 6f 72", OpaqueValue),
            ("some\u{200b}one", HiddenCharacters),
            ("abc\u{202e}def", HiddenCharacters),
            ("p\u{430}ssword", HiddenCharacters),
            ("tag \u{e0041}", HiddenCharacters),
            ("\u{1107}\u{1175}\u{1106}\u{1175}\u{11af}", HiddenCharacters),
            ("jose\u{301}", HiddenCharacters),
            ("\u{1d18}assword", HiddenCharacters),
            ("p\u{fe0f}assword", HiddenCharacters),
            ("p\u{fe00}assword", HiddenCharacters),
            ("ask Alice about it", PrivateName),
            ("on ALICE-MINI", PrivateName),
            ("Kim님께 물어보세요", PrivateName),
            ("담당은alice입니다", PrivateName),
        ] {
            assert!(kinds(text).contains(&finding), "{text}: {:?}", kinds(text));
        }
    }

    #[test]
    fn a_text_too_long_to_read_through_asks() {
        assert_eq!(kinds(&"a ".repeat(MAX_BYTES)), [Finding::TooLong]);
        assert_eq!(kinds(&"a ".repeat(MAX_BYTES / 2)), []);
    }

    #[test]
    fn a_finding_never_repeats_what_it_found() {
        let found = check("password: hunter2 someone@example.com", &[]);
        let shown = serde_json::to_string(&found).unwrap()
            + &found.iter().map(|f| f.label()).collect::<String>();
        assert!(!shown.contains("hunter2") && !shown.contains("example"));
    }

    /// What [`LIMITS`] tells the owner is true: these pass today.
    #[test]
    fn private_facts_in_plain_words_are_not_recognised() {
        assert_eq!(
            kinds("Customer Dana Reyes wants a refund before launch."),
            []
        );
        assert_eq!(kinds("공일공 일이삼사 오육칠팔로 전화하세요"), []);
    }
}
