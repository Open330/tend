<div align="center">

<img src="assets/logo.svg" alt="Tend 로고" width="300" />

**tmux에서 코딩 에이전트를 여러 개 돌리다 보면, 다른 창을 보는 사이 하나가 내
답을 기다리며 멈춰 있습니다.** Tend는 어느 것이 멈췄는지 알려 주고 그 pane으로
데려다줍니다.

[![CI](https://github.com/Open330/tend/actions/workflows/ci.yml/badge.svg)](https://github.com/Open330/tend/actions/workflows/ci.yml)
![MSRV](https://img.shields.io/badge/MSRV-1.89-informational)
![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)
![status](https://img.shields.io/badge/status-beta-yellow)

[미리 써보기](https://open330.github.io/tend/learn/) · [웹사이트](https://open330.github.io/tend/) · [English](README.md) · **한국어**

</div>

---

<div align="center">
  <img src="docs/first-look.gif" alt="tmux에서 tend status가 내 차례인 에이전트 하나를 알려 주고, tend go가 열 삭제 여부를 묻는 Claude Code 창을 엽니다. 답하면 작업이 끝납니다" width="860" />
  <br />
  <sub>빠르게 돌리지 않은 10초입니다. Claude Code와 Tend는 실제 프로그램이고, 프로젝트는 시험용이며 모델의 답은 미리 정해 둔 것입니다(<a href="scripts/first-look">녹화 방법</a>).</sub>
</div>

## 시작하기

tmux 3.x와, 그 안에서 이미 쓰고 있는 에이전트 CLI(Claude Code, Codex 등)가
필요합니다.

**1. 설치** (macOS, Linux. Rust와 root 권한은 필요 없습니다)

```bash
brew install open330/tap/tend
```

Homebrew가 없다면:

```bash
curl -fsSL https://raw.githubusercontent.com/Open330/tend/main/scripts/install.sh | sh
```

릴리스의 SHA-256을 확인하고, `~/.local/bin`이 `PATH`에 없으면 추가할 줄을
알려 줍니다.

**2. 에이전트 보기**

```bash
tend status
```

처음 실행하면 Tend 데몬을 시작하고, 직접 실행해 둔 Claude Code와 Codex를
찾아냅니다. tmux의 이름을 바꾸거나 프로그램을 다시 시작하지 않고, 설정도 바꾸지
않습니다.

**3. 나를 기다리는 에이전트로 이동**

```bash
tend go
```

`tend watch`는 모든 에이전트를 한 화면에 계속 보여 줍니다. `tend new "로그인 시간
초과 문제 수정"`은 현재 체크아웃에서 작업을 시작합니다.

훅이 없으면 Tend는 에이전트의 화면을 읽습니다. 그래서 에이전트가 새 버전에서 질문
화면을 바꾸면 알아보지 못할 수 있습니다. `tend init --component
claude-hooks,codex-hooks`로 훅을 연결하면 에이전트가 질문을 직접 알립니다. 적용
전에 바뀔 내용을 모두 보여 주고 파일을 백업합니다.

설치하거나 에이전트를 호출하지 않고 둘러보려면
[체험](docs/INSTALL.ko.md#설치-전-체험)을 실행하세요. Windows와 소스 빌드는
[다른 설치 방법](#다른-설치-방법)에, 휴대폰은
[휴대폰에서 쓰기](#휴대폰에서-쓰기)에 있습니다. Tend의 옛 이름인 Muxa를 쓰고
있었다면 [docs/MIGRATING_FROM_MUXA.ko.md](docs/MIGRATING_FROM_MUXA.ko.md)를
참고하세요.

### Mac용 Tend

```bash
brew install --cask open330/tap/tend-app
```

Tend를 열고 **작업 시작**을 선택하세요. 할 일을 적고
프로젝트 폴더와 설치된 에이전트를 고른 뒤 **시작**을 누르세요. 에이전트는 자기
권한 확인을 그대로 켠 채 시작하고, 권한을 물을 때마다 홈에 카드가 떠서 **이번만
허용** 또는 **거부**로 답합니다. 묻지 않고 일하게 둘 프로젝트에서만 **확인 없이 실행**에
체크하세요(프로젝트별로 기억됩니다). 시작에 아직 필요한 것이 있으면 버튼 위에
고치는 방법과 함께 나옵니다: tmux(Homebrew가 있으면 버튼 한 번, `brew install
tmux`), 에이전트 CLI, 로그인, 폴더 신뢰. 고치는 동안 적어 둔 내용은 상자에 그대로
남습니다.
에이전트가 질문하거나
오류를 만나면 그 작업은 **내 차례**로, 일을 마치면 **완료**로 옮겨 갑니다. 작업을
열어 답하고, 바뀐 내용은 Changes에서 diff로 확인합니다. 앱에 `tend`와 `tendd`가
들어 있지만, 에이전트 CLI(Claude Code, Codex, Antigravity CLI, opencode 중 하나)는
따로 설치해야 합니다. 팀 또는 라우트를 사용하려면 **작업 옵션**을 선택하세요. 둘러보고 싶을 때는 도움말 › 환영 안내…를 여세요.

<div align="center">
  <a href="docs/demo-video/tend-demo-ko.mp4"><img src="docs/demo-video/poster.png" alt="Mac용 Tend 홈에서 에이전트의 질문에 답한 뒤: 답한 카드가 진행 중으로 옮겨 가고 에이전트 패널에 Working이 표시됩니다" width="900" /></a>
  <br />
  <sub>▶ <a href="docs/demo-video/tend-demo-ko.mp4">70초 데모 영상 보기</a>: Mac용 Tend, 그리고 iPhone과 iPad (<a href="docs/demo-video/tend-demo.mp4">English captions</a>)</sub>
</div>

### 터미널에서 더 하기

`tend`는 추적 중인 에이전트가 있으면 바로 watch를 엽니다. 처음에는 **작업 시작**을
선택하거나 기존 터미널을 보거나 데모를 체험할 수 있습니다. 작업을 처음 시작할 때는
훅과 tmux 변경 사항을 미리 보여주고 백업합니다. 설정을 취소하면 작업도 시작하지
않습니다. 에이전트는 자체 권한 확인을 그대로 묻습니다. 첫 실행이나 폴더 신뢰
질문에 답해야 하면 Tend가 이 터미널에서 해당 페인을 엽니다. `tend attend --cycle`은
나를 기다리는 에이전트를 차례로 돕니다. 전체 명령 목록은 `tend --help --all`로
확인할 수 있습니다. macOS와 Linux에서는 herdr에서도, Windows 11에서는 rmux에서
동작합니다. [플랫폼](#플랫폼)을 참고하세요.

`tend onboard --quick --lang ko`는 연습용 에이전트로 **watch 열기 → 상태 확인 →
기다리는 에이전트로 이동**을 3단계로 해 보는 체험입니다. 실제 에이전트/API를
호출하지 않고, 끝나면 sandbox를 지웁니다.

## 알아 둘 말

| 말 | 뜻 |
| --- | --- |
| **프로젝트** | 코드가 바뀌는 폴더입니다. |
| **작업** | 첫 프롬프트부터 결과까지, 내가 맡긴 일 하나입니다. CLI와 문서에서는 *Work*라고 부릅니다. |
| **에이전트** | 작업을 맡아 수행하는 코딩 에이전트입니다. 나중에 같은 대화로 돌아갈 수 있습니다. |
| **내 차례** | 나를 기다리는 모든 것입니다. 질문, 오류, 수락할 결과가 여기에 모입니다. |

"리뷰"는 서로 다른 세 가지를 뜻할 수 있습니다. 이 문서에서는 이렇게 부릅니다.

- **의견 요청**: 다른 에이전트가 작업을 살펴봅니다(`tend peer`).
- **결과 수락**: 에이전트가 보고한 결과를 확인하고 수락합니다(`tend review`, 내 차례).
- **변경 사항 보기**: 무엇이 바뀌었는지 Git diff로 봅니다.

workspace, run, pane, room, peer, worker, pipeline, route, fleet은 필요할 때
그대로 쓸 수 있습니다. [tmux에서 작업 단위로 정리하기](#tmux에서-작업-단위로-정리하기)와
[docs/WORK_MODEL.md](docs/WORK_MODEL.md)를 참고하세요.

## 왜 Tend인가

- **지금 환경을 그대로 둡니다.** Claude Code, Codex, Antigravity CLI(`agy`),
  Copilot CLI의 hook과 opencode plugin event에서 에이전트 상태를 읽고, hook이
  없는 에이전트는 화면으로 감지합니다. 직접 띄운 에이전트도 함께 보이며, Tend로
  다시 띄울 필요가 없습니다.
- **누가 기다리는지 알려 줍니다.** Mac·웹·휴대폰 홈의 내 차례, 알림, tmux
  상태바, `tend watch` TUI로 보여 줍니다.
- **그 자리로 데려다 줍니다.** 작업을 열어 바로 답하거나, `tend attend`로 가장
  오래 막힌 pane으로 이동합니다. `--cycle`은 나를 기다리는 에이전트를 차례로 돕니다.
- **바뀐 내용을 보여 줍니다.** Mac에서는 Changes가 에이전트 폴더의 Git diff를
  터미널 옆에 보여 주고, 에이전트가 보고한 결과는 내 차례에서 수락을 기다립니다.
- **필요한 만큼 키울 수 있습니다.** 에이전트끼리 의견을 주고받게 하거나, 한
  작업에 여러 에이전트를 팀으로 붙이거나, 여러 호스트에 걸쳐 따라가거나,
  `tend mcp`로 한 에이전트가 나머지를 움직이게 할 수 있습니다. 알림과 이동은
  이 기능 없이도 동작합니다. [Direction](docs/DIRECTION.md)을 참고하세요.

> [!IMPORTANT]
> Beta입니다. event ingest, daemon, CLI, live TUI, desktop notification,
> stats/report는 end-to-end로 동작하지만 1.0 전까지 API가 바뀔 수 있습니다.

## 핵심 기능

| Surface | 기능 |
| --- | --- |
| Tend for Mac | Home(작업을 Your turn·In progress·Finished lane으로 표시)에서 시작해 Explore·Inbox·Ask·Shells·Files를 제공하는 네이티브 앱, libghostty 터미널과 알림. 네이티브 PTY는 `tendd`가 소유. |
| Tend for iPhone and iPad | 휴대폰에서 보는 Home. 질문에 답하고 결과를 결정하며, 허용하면 host와 agent를 보고 새 작업도 시작. 대시보드 하나와 페어링. [휴대폰에서 쓰기](#휴대폰에서-쓰기) 참고. |
| ChatGPT·Claude(원격 MCP) | ChatGPT나 Claude.ai에서 나를 기다리는 일을 묻고 답하며, 허용하면 host를 보고 새 작업도 시작합니다. 대시보드의 `/mcp` 주소를 쓰고, 앱마다 휴대폰처럼 승인합니다. [ChatGPT·Claude에서 쓰기](#chatgptclaude에서-쓰기) 참고. |
| Tend for Windows | Home 창(WebView2)과 알림 토스트를 제공하는 트레이 앱. [docs/WINDOWS.md](docs/WINDOWS.md#tend-for-windows-the-app) 참고. |
| Dashboard | `tendd`가 제공하는 선택적 loopback 웹 UI. Home(Mac과 같은 lane), Explore(모든 host의 pane), Settings(접근 권한, 페어링한 기기, 공유), Explore → Messages(협업 graph와 sequence)를 제공하고, [OIDC 로그인 기반 pane/window 공유](docs/DASHBOARD.md#invite-someone-to-a-pane)(조회/프롬프트 권한)를 지원. |
| `tend status-line` | active pane 기준 tmux `status-right` 한 줄 요약. |
| `tend peek` | `prefix + q` 오버레이: 각 pane의 실제 화면을 dim 배경으로 깔고 그 위에 handle(`@claude`)·tmux pane id와 agent의 상태·요약·최근 프롬프트/응답, Claude Code나 Codex에 입력해 두고 아직 처리되지 않은 프롬프트(`⧗3`), 아직 받지 않은 Tend 요청(`inbox 2`), 마지막 프롬프트 시각을 얹으며, 가장 최근에 프롬프트를 보낸 pane은 따로 표시함. 숫자 키로 이동. `|`로 확대하고 `Tab`으로 저장된 텍스트/터미널 원문을 전환. |
| `tend watch` | 기본 TUI. 나를 기다리는 agent와 질문을 먼저 보여 주고, `Tab`을 누르면 모든 session·window·pane과 preview, prompt, mailbox를 봅니다. |
| `tend dashboard` | `tend watch`의 Work board. `P`는 선택 Work의 모든 live agent에 prompt를 보내고 `A`는 모두 중단. |
| `tend attend` | input/choice/error로 가장 오래 막힌 agent로 점프. |
| `tend stats` / `tend stats report` | prompt history, agent 상태 시간, tmux foreground, human thinking 시간 분석. |
| `tend timeline` | agent 작업/대기/error, human interaction, tmux foreground를 full-screen TUI timeline으로 표시. |
| `tend stats activity` | stats/report에 들어간 raw duration ledger 조회. |
| BarShelf widget (macOS) | active/working/waiting/error agent를 host별(로컬 또는 SSH)로 메뉴바 popover에서 요약. |
| Notifications | agent가 attention을 필요로 할 때 desktop alert. |

## 플랫폼

| | macOS | Linux | Windows 11 (x64) | iPhone, iPad |
| --- | --- | --- | --- | --- |
| `tend`와 `tendd` | Homebrew, 릴리스 아카이브, 소스 | Homebrew, 릴리스 아카이브, 소스 | `install-tend.ps1`(v0.10.23 다음 릴리스부터), 소스 | 없음 |
| 관측하는 pane | tmux, herdr, rmux | tmux, herdr, rmux | rmux, 또는 WSL2 안의 tmux | 없음 |
| 앱 | Tend for Mac(Homebrew cask, 공증된 DMG) | 없음. 대시보드를 사용 | Tend for Windows 트레이 앱(릴리스 zip에 포함) | Tend for iPhone and iPad(TestFlight, 소유자 기기 전용. 그 밖에는 직접 빌드) |
| 웹 대시보드 | 지원 | 지원 | 지원 | Safari 또는 앱으로 사용 |

릴리스 아카이브는 `aarch64-apple-darwin`, `x86_64-apple-darwin`,
`aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu`용으로 나오고,
`x86_64-pc-windows-msvc`용은 v0.10.23 다음 릴리스부터 나옵니다. 어느 앱도
App Store, Mac App Store, winget에 올라가 있지 않습니다. Mac 앱은 서명과 공증을
거쳤지만 Windows 바이너리는 코드 서명이 되어 있지 않습니다.

## 다른 설치 방법

### macOS

위의 cask 명령이 Mac용 Tend를 설치합니다. 공증된 앱이고, 앱 안에 업데이트
기능이 없으므로 Homebrew로 업데이트합니다. 앱 안에 `tend`와 `tendd`가 들어 있어서
formula 없이도 동작합니다. CLI를 `PATH`에 두려면 `brew install open330/tap/tend`를
실행하세요.
[docs/INSTALL.ko.md](docs/INSTALL.ko.md#tend-for-mac)를 참고하세요.

### Linux

같은 Homebrew formula를 Linux용 Homebrew(arm64, x86_64)에서도 쓸 수 있습니다.
Homebrew 없이 설치하려면 [위의](#시작하기) 설치 스크립트를 쓰세요. 릴리스의 `tend`와
`tendd`를 `~/.local/bin`에 둡니다. 릴리스에는 glibc가 필요해서 Alpine에서는 소스로
빌드해야 합니다.
`tend init`은 `tendd`용 systemd user unit도 설치할 수 있습니다.

### Windows

릴리스마다 Windows 11(x64)용 CLI, 데몬, 트레이 앱이 함께 배포됩니다. 관리자 권한 없이 현재 사용자에게만 설치합니다.

```powershell
irm https://github.com/Open330/tend/releases/latest/download/install-tend.ps1 -OutFile install-tend.ps1
powershell -ExecutionPolicy Bypass -File install-tend.ps1
```

스크립트는 SHA-256을 확인하고, Tend를 PATH에 추가하며, 로그온할 때 tendd를,
Windows가 시작할 때 tend-app을 실행하도록 등록합니다. 다시 실행하면
업그레이드하고, `-Uninstall`을 붙이면 제거합니다. 바이너리는 아직 코드 서명이
되어 있지 않고 winget 패키지도 없습니다. 이 때문에 Windows가 무엇을 표시하는지,
그리고 Tend가 pane을 보려면 필요한 rmux는
[docs/WINDOWS.md](docs/WINDOWS.md#install-a-release)에 정리했습니다.

### 소스에서 설치

Rust 1.89 이상이 필요합니다.

```bash
git clone https://github.com/Open330/tend.git
cd tend
cargo install --path crates/tendd --locked
cargo install --path crates/tend-cli --locked
tend init
```

확인:

```bash
tend daemon start
tend daemon status
tend status
tend watch
```

### Tend for Mac 빌드

네이티브 macOS 앱은 libghostty 터미널을 내장하고, 셸과 에이전트는 `tendd`에 둡니다.
그래서 앱을 닫아도 셸과 에이전트는 멈추지 않습니다. Ghostty, 그 Swift surface,
필요한 Zig 컴파일러는 버전을 고정하고 검증하며, Tend는 미리 빌드된 터미널
바이너리를 쓰지 않고 자체 XCFramework를 로컬에서 빌드합니다.

```bash
brew install xcodegen
apps/tend-macos/Scripts/build-app.sh --open
```

빌드한 뒤 `apps/tend-macos/Scripts/smoke-test.sh`로 비대화형 스모크 테스트를
실행할 수 있습니다. 구조, 빌드 입력, IPC 계약은 [Tend for Mac](docs/MACOS.md)에
있습니다.

## 휴대폰에서 쓰기

Tend for iPhone and iPad는 Tend 대시보드 하나의 Home을 보여 줍니다. 나를 기다리는
일, 진행 중인 일, 끝난 일이 표시됩니다. 지금은 소유자 기기에서만 TestFlight로
쓰고 있고 App Store에는 없습니다. 다른 사람은
[apps/tend-ios](apps/tend-ios/README.md)에서 직접 빌드합니다.

휴대폰은 대시보드와 통신하므로, 대시보드를 켜고 휴대폰에서 HTTPS로 접속할 수
있게 해야 합니다. 대시보드는 loopback에 두고, 그 앞에 TLS를 처리하는 reverse
proxy나 터널을 둡니다([docs/DASHBOARD.md](docs/DASHBOARD.md) 참고). 일반
`http://` 주소는 loopback 주소(`127.0.0.1`, `localhost`, `[::1]`)에만 허용되므로
로컬 개발과 시뮬레이터에서만 쓸 수 있습니다.

**페어링.** 앱에 대시보드 주소를 입력하면 `BCDF-GHJK` 같은 코드가 표시됩니다.
대시보드에서 **Settings → Manage access… → Devices**를 열고 그 코드를 입력합니다.
휴대폰은 대시보드 토큰을 받지 않고 pane에 입력하지도 않으며, 자기 전용 키를 받습니다.

**권한 범위.** 승인하는 operator가 둘 중 하나를 고릅니다.

- **decide**(기본값): 대시보드가 다루는 모든 host에서 질문을 읽고 답하며,
  결과를 승인하거나 거절합니다.
- **operate**(따로 표시되는 체크 상자이며 기본으로 꺼져 있음): 위 권한에 더해
  각 host의 상태, 에이전트, 에이전트의 최근 출력을 보고, host의 pipeline으로
  에이전트가 이미 쓰는 프로젝트 폴더에서 **새** 작업을 시작합니다. 기존 Work를
  지정하거나 멈출 수는 없고, 작업을 시작하려면 `[dashboard] allow_work_start`가
  켜져 있어야 합니다.

**위험.** 결정은 실제 권한입니다. 답 하나로 에이전트가 작업을 진행할 수 있습니다.
휴대폰에서 시작한 작업은 다른 `tend work up`과 마찬가지로 권한 확인을 건너뛰고
에이전트를 실행합니다. 지금 손에 든 기기에 표시된 코드만 승인하세요. 누군가 보내
준 코드를 승인하면 *그 사람의* 기기가 페어링됩니다. 페어링은 최대 90일 유지되고,
30일 동안 쓰지 않으면 끝납니다. 기기를 잃어버리면 같은 Devices 목록에서 바로
**Limit to deciding**이나 **Remove**를 누르세요. 승인한 operator를 제거하거나
대시보드 토큰을 바꿔도 페어링은 풀리지 않습니다. 자세한 내용은
[docs/DASHBOARD.md](docs/DASHBOARD.md#paired-devices)에 있습니다.

## ChatGPT·Claude에서 쓰기

대시보드는 **원격 MCP** 주소(`https://<대시보드 주소>/mcp`)를 제공할 수 있습니다.
이 주소를 연결하면 ChatGPT나 Claude.ai가 Tend를 대신 확인하고 답합니다. 예를
들어 "Tend에서 내가 볼 거 있어?", "배포 질문에 yes로 답해 줘", "rtzr에서 뭐
하고 있어?", "api 폴더에서 리뷰 파이프라인 시작해 줘"라고 물을 수 있습니다.
기본값은 꺼져 있습니다.

1. **켜기.** 휴대폰과 같은 HTTPS 대시보드(reverse proxy나 터널), `auth = "token"`,
   `[dashboard]`의 `remote_mcp = true`가 필요합니다. 설정한 뒤 `tendd`를 다시
   시작합니다.
2. **앱에 추가하기.** ChatGPT는 **Plugins**에서 사용자 지정 MCP 서버를 추가하고,
   Claude.ai는 **Settings → Connectors → Add custom connector**를 엽니다. 이름은
   `Tend`, 주소는 `https://<대시보드 주소>/mcp`, 인증은 **OAuth**로 하고 Client ID와
   Secret은 비워 둡니다. ChatGPT 아이콘은 선택이며 10KB 이하 PNG여야 합니다.
3. **승인하기.** 앱이 8자리 코드가 적힌 Tend 페이지를 엽니다. 대시보드에서
   **Access → Pair a device**에 그 코드를 넣고, 이름이 `ChatGPT · chatgpt.com`(또는
   `Claude · claude.ai`)인지 확인한 뒤 **Approve**를 누릅니다. 앱이 host와 agent를
   보고 작업을 시작해야 할 때만 **Allow this device to see hosts, agents, and
   recent output**에 체크합니다(**operate** 권한).

**복사할 토큰은 없습니다.** OAuth가 앱 전용 키를 발급하고, 그 키는
**Access → Paired devices**에서 언제든 **Limit**(권한 낮추기)하거나 **Remove**할 수
있습니다. 앱이 받는 권한은 휴대폰과 같아서(**read**, **decide**, 선택하면
**operate**) pane 입력, Fleet 명령, 비밀값 조회는 할 수 없습니다. 다만 질문에
답하는 것은 휴대폰에서와 마찬가지로 실제 권한입니다. 설정, 문제 해결, 프로토콜은
[docs/REMOTE_MCP.ko.md](docs/REMOTE_MCP.ko.md)와
[docs/REMOTE_MCP.md](docs/REMOTE_MCP.md)에 있습니다.

## 고급: tmux와 `tend watch` 익히기

설치 없이 [브라우저에서 Tend를 미리 써보세요](https://open330.github.io/tend/learn/).
터미널에 직접 입력하고, 지금 필요한 키를 한 단계씩 안내받습니다.

| 어디서 시작할까요? | 해볼 수 있는 것 |
| --- | --- |
| [tmux 기본부터](https://open330.github.io/tend/learn/?track=basics) | 일반 셸에서 준비된 session에 연결하고 session → window → pane 구조, pane 이동·확대, window 전환을 익힙니다. |
| [watch에서 협업까지](https://open330.github.io/tend/learn/?track=attention) | 기다리는 에이전트에 답하고 리뷰를 요청한 뒤 mailbox에서 답장을 읽습니다. |
| [작업공간 이동](https://open330.github.io/tend/learn/?track=workspace) | watch의 트리와 검색으로 session·window·pane을 찾아 이동합니다. |
| [화면 살펴보기](https://open330.github.io/tend/learn/?track=inspect) | 미리보기, 터미널 원문, inspector 비율, 도움말을 사용합니다. |
| [자유 탐색](https://open330.github.io/tend/learn/?track=free) | 전체 단축키를 보며 여러 session과 window를 자유롭게 둘러봅니다. |

다음 안내가 표시되면 **Alt + Enter**(Mac에서는 Option + Return)로 클릭 없이
진행할 수 있습니다. 안내를 바꿔도 같은 터미널과 요청 기록이 이어집니다. 브라우저 안에서 동작하는
시뮬레이션으로, 실제 셸 명령이나 에이전트/API를 실행하지 않습니다.

tmux, [rmux](https://rmux.io), [herdr](https://herdr.dev)를 동시에 관찰할 수
있고, zellij는 CLI baseline을 지원합니다.

<div align="center">
  <img src="docs/demo.gif" alt="tend watch에서 여러 agent의 상태를 한눈에 확인하고 필요한 agent로 이동하는 모습" width="900" />
</div>

기존 16단계 상세 학습은 `tend onboard`, 문서 체험은
`tend onboard --quick --print --lang ko`로 볼 수 있습니다. 실제 CLI를 설치 없이
실행해보려면 일회용 tmux server에서 전체 tour를 체험할 수 있습니다. script가
checksum을 검증한 release 바이너리로 진짜 `tend onboard`를 실행하고, 끝나면
지웁니다. 기존 tmux server는 건드리지 않습니다. 지원되는 release 플랫폼과
network가 필요하고 live tour에는 tmux도 필요합니다. non-interactive 가이드는
`tend onboard --print`로 볼 수 있습니다.

```bash
curl -fsSL https://raw.githubusercontent.com/Open330/tend/main/scripts/onboard.sh | sh -s -- --lang ko
```

## tmux에서 작업 단위로 정리하기

선택 사항입니다. 지금 쓰는 tmux 배치를 그대로 두어도 됩니다. 에이전트가 실행될
자리까지 Tend에 맡기고 싶다면 tmux에 작업 모델을 입힐 수 있습니다.

Tend는 tmux를 단순한 terminal pane 모음이 아니라 지속적인 작업 실행 모델로
사용합니다.

| tmux 객체 | Tend에서의 의미 | 사용 방식 |
| --- | --- | --- |
| **session** | workspace 실행 context | 한 workspace의 활성 Run window를 담습니다. |
| **window** | Work의 활성 Run | 안정적인 Work identity에 연결되며 window 종료는 Work 삭제가 아니라 Run 종료입니다. |
| **pane** | agent 실행 surface | implementer, reviewer, helper Agent session을 Run에 연결합니다. |

권장 workflow도 이 모델을 그대로 따릅니다.

1. work ID를 시작하면 Tend가 workspace session을 생성하거나 재사용하고 work
   window와 첫 agent pane을 만듭니다.
2. 같은 Work Run에 agent pane을 추가하며 다른 Work는 sibling Run window를 사용합니다.
3. `tend watch`에서 상태 확인, preview, 메시지, 제어를 수행하거나 agent가
   `tend mcp`를 통해 같은 정책으로 다른 agent를 관리합니다.
4. 작업이 끝나면 agent pane, work window 또는 workspace session을 명시적으로
   닫습니다. Tend는 unmanaged tmux 객체를 종료하지 않습니다.

Linear/GitHub/Jira issue는 Work에 연결되는 선택적 외부 참조이며 Work 자체나 로컬
단계가 아닙니다. [Work domain model](docs/WORK_MODEL.md)을 참고하세요. 요약하면
**Workspace → Work → Run → Agent session**이며 tmux는 현재 실행 binding입니다.
`tend onboard`는 전용 일회용 tmux server, daemon, mailbox를 만든 뒤 실제
`tmux new-session`부터 계층, detach/attach, sandbox agent, Tend watch·attend·message
workflow까지 하나의 시나리오로 익히게 합니다. 기존 tmux server는 건드리지 않고
종료할 때 sandbox 전체를 삭제합니다.

### 오래된 에이전트 기록 삭제

Tend를 재설치해도 registry는 보존됩니다. cmux는 일부 surface만 관측하므로
에이전트가 종료되어도 pane 정보가 있는 기록이 남을 수 있습니다.
`tend registry prune`은 pane, surface, pid가 없는 orphan 기록만 삭제합니다.
`tend status --json`에서 해당 기록의 `agent_session_id`를 확인한 뒤 실행합니다.

```sh
tend registry forget <agent_session_id>
# 확인을 생략하려면 --yes를 추가합니다.
```

지정한 registry 기록 하나만 삭제하며 프로세스나 터미널은 종료하지 않습니다.
실행 중인 에이전트는 이후 hook이나 scan으로 다시 등록될 수 있습니다. 프롬프트 이력은 보존됩니다.

### 에이전트가 사람의 확인을 요청하기

에이전트는 `tend msg attention "staging 배포를 승인해 주세요" --action approval`
또는 MCP `tend_request_attention`을 호출할 수 있습니다. 승인·선택·정보가 꼭 필요한
요청을 연결된 Fleet 호스트 전체에서 모아 Mac 앱의 Attention·Inbox·Dock 배지·알림으로
보여줍니다. 어느 기기에서 답하든 같은 요청의 처리 상태를 다른 연결된 기기에서도
확인할 수 있습니다. [여러 기기 연결 방법](docs/FLEET.ko.md#여러-기기에서-같은-사람-확인-요청-받기)을 참고하세요.

### `tend watch`에서 바로 협업합니다

기억할 규칙은 하나입니다. **tmux window 하나가 협업 room 하나**입니다.
watch/dashboard에서 사람이 보낸 메시지는 operator console이 발신자가 되고, 선택한
agent가 수신자가 됩니다. agent가 MCP나 CLI로 보낸 요청은 해당 agent가 발신자입니다.

최초 한 번만 `~/.config/tend/config.toml`에 다음 설정을 넣고 `tendd`를 재시작한
뒤 `tend init`으로 `prefix+s` watch popup을 설치합니다.

```toml
[collaboration]
enabled = true
wake = "idle_only"
# 기본값: operator 본문은 직접 전달하고 agent 발신 본문은 mailbox에 둡니다.
wake_payload = "operator_full"
```

감지된 Codex와 Claude Code에 공통 협업 지침·스킬 심링크·MCP를 연결한 뒤 실행 중인
agent를 다시 시작합니다. `standard` preset에도 포함됩니다.

```bash
tend init --component agent-instructions,agent-skills,agent-mcp
```

기존 사용자 설정을 보존하고 Codex에 필요한 pane 환경변수 전달도 설정합니다.
정본 경로와 업데이트·제거는 [전역 에이전트 연동](docs/AGENT_INTEGRATION.ko.md),
수동 MCP 등록은 [MCP 문서](docs/MCP.md)를 참고하세요.

연결된 agent에는 같은 room의 peer를 read-only reviewer 또는 좁은 범위의 실행
subagent로 활용하라는 협업 지침이 자동으로 노출됩니다.

연결된 Claude 또는 Codex 대화 안에서 바로 동료를 호출할 수도 있습니다. agent가
다음 표현을 Tend의 durable peer-call 도구로 변환합니다.

```text
@peer 현재 변경사항을 리뷰해줘
@codex /review-plan-feedback commit abc123을 context로 사용해줘
@peer의 보고를 요약하고 타당한 조언만 반영해줘
```

`@peer`와 `@tend-peer`는 Tend 협업 전용 표현입니다. 새 요청은 peer-call 도구로,
기존 peer 보고는 durable mailbox 보고 도구로 연결되며 명시적인 PR 참조 없이는
GitHub PR을 의미하지 않습니다. `@peer`는 같은 window의 정상 agent를 결정적으로
선택하고, `@claude`, `@codex`,
`@agy`, `@alias`, `role:name`으로 대상을 좁힐 수 있습니다. 기본 계약은
`REVIEW · READ-ONLY`입니다. 변경 실행은 명시적인 task 승인, 새 agent pane 생성은
별도 확인이 있어야 합니다. Tend를 업그레이드하거나 등록된 스킬을 바꾼 뒤에는
실행 중이던 agent를 재시작해야 MCP process가 새 도구와 템플릿을 읽습니다.

`tend doctor`에서 synthetic으로 표시되는 agent는 안정적인 session identity가
생길 때까지 협업 대상에서 제외됩니다. 새 prompt로 hook을 발생시키거나 agent를
재시작한 뒤 다시 확인하세요.

평소에는:

1. 같은 tmux window의 두 pane에서 agent를 각각 실행합니다.
2. 어느 pane에서든 `prefix`를 누르고 놓은 뒤 `s`로 watch를 엽니다.
   트리에서 session·window·pane을 찾거나 `/`로 검색합니다.
3. 상대 agent를 선택하고 `m`으로 요청을 작성한 뒤 `Enter`로 보냅니다.
   `M` mailbox에서 받은 메시지와 보낸 요청·답장을 확인합니다.

기본 prefix는 **Ctrl과 b를 함께 누른 뒤 두 키를 놓는 것**입니다. 이후 `s`를
누릅니다. watch 안에서는 prefix 없이 아래 키를 사용합니다.

| 키 | 동작 |
| --- | --- |
| `j` / `↓`, `k` / `↑` | 다음 / 이전 항목 선택 |
| `h` / `l`, `←` / `→` | 상위·하위 항목으로 이동 |
| `/` | 에이전트·작업공간 검색 |
| `Enter` | 선택한 대상으로 연결 |
| `o` | 선택한 pane 미리보기 |
| `m` | 메시지 작성 |
| `M` | mailbox 열기 |
| `?` | 전체 도움말 |
| `q` | watch를 닫고 원래 pane으로 복귀 |

agent pane에서 `prefix+M`, 또는 로컬 watch의 agent 행에서 `Alt-M`을 누르면
실행을 유지한 채 새 session/window나 기존 window로 이동합니다. 같은 메뉴에서
목적지 검색, 따라가기/현재 화면 유지, 분할 방향, 이전 위치 복귀를 선택합니다.
window 행에서 `Alt-M`을 누르면 모든 pane과 레이아웃을 함께 옮기며,
popup의 `Ctrl-W`로 pane/window 범위를 전환할 수 있습니다.
[agent 이동 안내](docs/WATCH.ko.md#실행-중인-agent-이동)를 참고하세요.

window에서 `M`을 누르면 room 전체를, session에서는 모든 window를 window별로 묶은
read-only 이력을 봅니다. collaboration 화면의 `v`는 최신순 table과 시간순 sequence를
전환하며 `tend watch --screen collab --collab-layout sequence`로 바로 열 수 있습니다.
Web dashboard에는 room을 넘나드는 node-edge graph, sequence drill-down, filter, cursor
pagination이 있습니다. Durable history는 `collaboration.sqlite3`에 index되고 기존
`collaboration.json`은 한 번 import한 뒤 직접 archive/remove할 때까지 migration
backup이자 중복 사본으로 남습니다.

일반 shell pane에서 watch를 열어도 operator console이 발신자이므로 메시지를 보낼 수
있습니다. 설정과 응답 흐름은
[docs/COLLABORATION.ko.md](docs/COLLABORATION.ko.md)를 참고하세요.

설치 모드, `tend init` preset, systemd, 수동 hook wiring, rollback은
[docs/INSTALL.ko.md](docs/INSTALL.ko.md)에 정리했습니다.

## 핵심 명령어

기본 tmux 운영 정책은 workspace 실행 context를 session에, Work의 활성 Run을
window에, Agent session을 pane에 연결합니다. `tend onboard`는 이 mapping을 전용
sandbox에서 실행하는 16단계 live tour입니다. 실제 session과 window를 만들고 tree를
확인하며 detach/attach를 거친 뒤 pane을 나누고 scripted agent를 시작합니다. 이어
실제 `tend watch`, `tend attend`, `tend msg`를 실제 sandbox mailbox에 사용합니다.
narration은 tmux와 Tend state를 관찰해 진행하며 key를 가로채지 않습니다. 한국어
locale에서는 한글을 자동 선택하고 `--lang ko`로 명시하거나 도중 `F2`로 전환할 수
있습니다. `--print`는 tmux를 시작하지 않고 같은 16단계 written guide를 출력합니다.

| Command | 목적 |
| --- | --- |
| `tend status [--flat\|--json] [-v]` | 추적 중인 agent를 session / window / pane 트리로 보여 줌(`--flat`: agent당 한 줄), 또는 desktop integration용 versioned JSON snapshot. `-v`는 각 행의 상태가 어디서 왔는지(`hook`, `provider_record`, `~screen`, `~timing` 등, `~`는 추정)도 보여 줌. |
| `tend watch [--view session\|window\|pane]` | 나를 기다리는 agent가 먼저 나옵니다. `Tab`이나 `--view`로 workspace → work → agent 트리를 엽니다. |
| `tend dashboard [--since today]` | watch Work board: agent별/Work 일괄 prompt·중단, agent로서 메시지·메일함, 협업 수, ACT/WACT 요약. |
| `tend attend [--cycle] [--list]` | attention이 필요한 agent로 focus 또는 list. |
| `tend status-line [--pane %N]` | tmux status-line 출력. |
| `tend peek [--plain] [--expanded]` | 현재 tmux window의 pane별 오버레이. `--plain`은 텍스트로 출력. 오버레이는 tmux popup이므로 이를 그릴 수 없는 환경 — client를 붙이지 않는 프런트엔드(cmux), control mode 클라이언트(`tmux -CC` — amux, iTerm2) — 에서는 텍스트 리포트로 대체하고 이유를 stderr에 알림. |
| `tend recap [--pane %N]` | 보관된 disk history에서 최근 prompt 조회. |
| `tend agent search '질문'` / `tend agent read EVENT_ID` | 한국어·영어 질문으로 Claude·Codex의 과거 대화와 명령을 검색하고 앞뒤 원문·도구 실행 결과를 조회. [사용법](docs/AGENT_RECORDS.md). |
| `tend peers` / `tend identity` / `tend msg` | 같은 tmux window의 agent를 찾고 이름/역할을 지정해 durable request/reply 메시지를 주고받음. |
| `tend skill add/list/show/remove` | watch/dashboard 메시지, watch ask, MCP peer call에서 사용할 `/` prompt 템플릿 관리. |
| `tend fleet host add/list/label/annotate/doctor` | physical SSH node와 Kubernetes-style label/annotation 관리. |
| `tend fleet status/watch/capture/send/attach` | 중앙 host → session → window → pane(agent) 관측/제어. |
| `tend stats --since today` | WACT/ACT/WORK/WAIT 중심 summary. day/project/agent/session 단위로 묶을 수 있고, `--graph`는 WACT 시간 그래프만, `--verbose`는 진단 컬럼을 표시. |
| `tend stats report --since week` | day/project/agent/session 모든 breakdown을 ACT/WACT 중심 테이블로 표시 (`--json` / `--markdown`로 export). |
| `tend timeline --since today` | session별로 묶은 interactive timeline. `--session main`, `--agent codex`로 필터링하고 `--sort waiting` 정렬이나 `--view heatmap`을 사용할 수 있음. |
| `tend stats activity --type agent\|tmux\|human` | raw activity ledger interval 조회. |
| `tend registry sync` / `prune` / `forget` / `panes` | registry backfill, orphan 정리, 정확한 agent session ID로 기록 삭제, pane host 목록. |
| `tend agent start --agent codex [--host auto\|native\|tmux]` | allowlist agent 실행. `auto`는 실제 tmux 셸에서는 tmux를, 일반 터미널에서는 tend-owned PTY를 사용. |
| `tend work start tend-onboarding --workspace tend --agent codex ...` | workspace session과 work window를 만들거나 재사용하고 agent pane을 추가. |
| `tend workspace list/show/close` | workspace/project session을 조회하거나 명시적으로 종료. |
| `tend work list/show/close [--workspace tend]` | Work와 현재 Run binding을 조회하거나 Run window를 명시적으로 종료. |
| `tend agent start --host tmux --workspace tend --work tend-onboarding ...` | allowlist agent pane을 managed tmux Work window에 추가. MCP에서는 `tend_start_agent`로 제공. |
| `tend agent control (--pane %N\|--session pty-N) --action interrupt` | managed tmux pane 또는 tend-owned PTY agent session 하나를 중단하거나 명시적으로 종료. |
| `tend onboard [--tour live] [--lang auto\|en\|ko]` | 전용 sandbox에서 실제 tmux, watch, attend, mailbox를 다루는 16단계 tour. 기존 tmux 안에서는 실행을 거부합니다. `F2` 언어 전환, `--no-quiz`의 즉시 `F12` 제공, `--print` guide를 지원합니다. |
| `tend mcp` | coding agent가 상태 확인, 메시지, pane capture, 변경 대기, tmux lifecycle을 Tend를 통해 수행하는 MCP stdio server. [docs/MCP.md](docs/MCP.md) 참고. |
| `tend snapshot` | 이 멀티플렉서의 작업 공간 — 세션·윈도우·pane·geometry·작업 디렉터리, 그리고 각 pane이 실행 중인 커맨드라인 — 을 `$XDG_DATA_HOME/tend/snapshots`에 캡처. |
| `tend restore [DIR] [--run]` | 스냅샷에서 작업 공간 재구성. `--run` 없이는 계획만 출력 — 해당 세션이 남아 있는 서버에 복원하면 pane이 교체되지 않고 추가되기 때문. |
| `tend reload mcp [--codex-home DIR]` | 실행 중인 Codex 프로필의 MCP 전체 갱신을 요청합니다. API 수락은 `queued`로 표시하고 새 연결이 확인되지 않으면 종료 코드 2를 반환합니다. app-server·pane은 재시작하지 않습니다. `--all`은 오래된 공유 Codex 프로필, `--dry-run`은 범위 확인용입니다. |
| `tend reload mux [--snapshot DIR]` | 아래 전체 멀티플렉서 reload의 명시적 이름입니다. |
| `tend reload [--snapshot DIR]` | 스냅샷 → 멀티플렉서 재시작 → 작업 공간 복원. 새 tmux/rmux 빌드를 pane 서른 개를 손으로 다시 만들지 않고 적용하는 방법. 재시작 대상 서버 **바깥**에서 실행하며, tend가 추적하던 pane은 자기 대화로 돌아온다. |
| `tend init` | install/uninstall wizard. |
| `tendd` | daemon process. |

자주 쓰는 stats query:

```bash
tend stats --since today --group-by session
tend stats --since yesterday --group-by project
tend stats report --since last-week
tend timeline --since today --session main
tend timeline --since today --exclude-session 'monitor*'
tend stats --since month --exclude-pane '%42' --exclude-session 'monitor*'
tend timeline --since today --group-by kind --sort waiting
tend timeline --view heatmap --since 12w
tend timeline --day 2026-06-06
tend stats activity --since today --type human
```

`--since`는 `today`, `yesterday`, 최근 7일 rolling window인 `week`, 최근
30일 rolling window인 `month`, 저번주 월요일-일요일 구간인 `last-week` /
`"last week"`, 이전 달력 월인 `last-month` / `"last month"`, `24h`/`7d`/`4w`
같은 rolling duration, `2026-06-06` 같은 local date, RFC3339 timestamp,
`all`을 받습니다. `HUMAN`, `THINK`, `ACT`를 포함한
ledger 판정 기준은 [docs/ACTIVITY.ko.md](docs/ACTIVITY.ko.md)에 있습니다.

계속 켜둔 monitoring scope는 `tend stats`, `tend stats report`, `tend timeline`에서
`--exclude-pane`, `--exclude-session`으로 제외할 수 있습니다. 패턴은
case-sensitive이고 `*`, `?` wildcard를 지원합니다. 예:
`--exclude-session 'monitor*'`.

## 지원 에이전트

**훅 기반(authoritative).** 기존 훅/이벤트 시스템에 연결해 정확한 상태
전이를 받습니다:

| Agent | 상태 | Config |
| --- | --- | --- |
| Claude Code | 지원 | `~/.claude/settings.json` |
| OpenAI Codex | 지원 | `~/.codex/config.toml` |
| Google Antigravity CLI (`agy`) | 지원 | `~/.gemini/config/hooks.json` — [문서](docs/ANTIGRAVITY.md) |
| opencode | 지원 (plugin event) | `~/.config/opencode/plugins/tend.ts`(1.x), `plugins/tend/tui.ts`(2.x) — [문서](docs/OPENCODE.md) |
| GitHub Copilot CLI | 지원 (관찰만, 실행은 안 함) | `~/.copilot/hooks/tend.json` — [문서](docs/COPILOT.md) |

Google Gemini CLI는 더 이상 지원하지 않습니다. 후속인 Antigravity CLI를 쓰세요.
`tend init`이 예전 tend가 `~/.gemini/settings.json`에 쓴 hook을 지우고,
남아 있으면 `tend doctor`가 알려 줍니다.

데몬은 Codex 세션 rollout 로그도 2초마다 읽어 hook에서 빠진 활동과 턴 완료를
보완합니다. 사용량 비율과 credit 정보는 통계이며, 실제 한도 오류가 있어야
quota error로 표시합니다.

**화면 감지(fallback).** 훅이 없는 에이전트는 pane 내용을 TOML 매니페스트로
분류합니다 — `agy`, `codex`, `cursor-agent`, `amp`, `copilot`, `aider`, `goose`용
매니페스트가 기본 번들로 제공되며 사용자가 확장 가능. 훅이 있으면 훅이 우선하되
예외가 하나 있습니다: `agy`는 승인 프롬프트에 대한 훅이 없어서 그 신호만은
화면 감지가 계속 담당합니다.
[docs/SCREEN_DETECTION.md](docs/SCREEN_DETECTION.md) 참고.

## Fleet host

로컬 tendd를 현재 장비와 여러 SSH host의 중앙 controller로 사용할 수 있습니다.
controller 장비는 별도 Fleet 설정 없이 즉시 `local` node로 나타납니다. 각 physical node는
stable UUID와 label/annotation metadata를 가지며 controller는 node마다 persistent outbound
SSH stdio relay와 독립적인 last-known cache를 유지합니다. 기본값은 `observe`이고
`control`은 host별로 명시해야 합니다. 원격 TCP listener는 열지 않습니다.

```bash
tend fleet status                         # local은 이미 표시됨
tend fleet status -L environment,region   # 필요한 label column만 추가
tend fleet status -o wide                 # 공간에 따라 hostname/version/latency
tend fleet host label local environment=development
tend fleet host add dev tend-devbox --label environment=development --mode observe
tend fleet host doctor dev
tend fleet watch
# 같은 진입점: tend watch --fleet
# `tend init`은 이 화면을 tmux prefix+S에 연결함(local watch는 prefix+s 유지)
# local 하나뿐이면 불필요한 host row 없이 완전한 native watch 사용
```

selector, TUI key, 보안/성능, MCP/dashboard API는
[docs/FLEET.ko.md](docs/FLEET.ko.md)를 참고하세요.

## Pane backend

tend는 여러 터미널 멀티플렉서 백엔드에서 에이전트를 관측하며, 여러 호스트를
동시에 볼 수 있습니다(tmux→herdr 마이그레이션 등):

| 호스트 | 상태 | 비고 |
| --- | --- | --- |
| tmux | 전체 | 기본 백엔드. |
| [herdr](https://herdr.dev) | 전체 | herdr 소켓 API 경유; [docs/HERDR.md](docs/HERDR.md). |
| cmux | Labs (adopt 전용) | hook 환경으로 현재 surface를 식별해 이동·텍스트 전송만 지원하며 전체 inventory·pid map·capture는 없음. [docs/CMUX.md](docs/CMUX.md) 참고. |
| zellij | Labs (adopt 전용) | hook이 붙은 pane 관찰과 이동만 지원하며 capture·send는 없음. WASM 플러그인 계획은 중단. |

여러 호스트 동시 관측은 [docs/MULTI_HOST.md](docs/MULTI_HOST.md) 참고.

## 상세 문서

| Topic | Doc |
| --- | --- |
| 설치와 wiring | [docs/INSTALL.ko.md](docs/INSTALL.ko.md) |
| 온보딩과 work/agent 운영 정책 | [docs/ONBOARDING.ko.md](docs/ONBOARDING.ko.md) |
| MCP control plane (`tend mcp`) | [docs/MCP.md](docs/MCP.md) |
| ChatGPT·Claude.ai(원격 MCP) | [docs/REMOTE_MCP.ko.md](docs/REMOTE_MCP.ko.md) · [English](docs/REMOTE_MCP.md) |
| Physical SSH fleet | [docs/FLEET.ko.md](docs/FLEET.ko.md) |
| Windows(설치, rmux, 트레이 앱) | [docs/WINDOWS.md](docs/WINDOWS.md) |
| Tend for Mac | [docs/MACOS.md](docs/MACOS.md) |
| Tend for iPhone and iPad(빌드와 테스트) | [apps/tend-ios/README.md](apps/tend-ios/README.md) |
| 페어링한 기기(휴대폰 페어링과 권한 범위) | [docs/DASHBOARD.md#paired-devices](docs/DASHBOARD.md#paired-devices) |
| Live TUI와 prompt composer | [docs/WATCH.ko.md](docs/WATCH.ko.md) |
| CLI dashboard | [docs/DASHBOARD_CLI.ko.md](docs/DASHBOARD_CLI.ko.md) |
| Stats, report, activity ledger | [docs/ACTIVITY.ko.md](docs/ACTIVITY.ko.md) |
| Timeline TUI와 dashboard graph | [docs/TIMELINE.ko.md](docs/TIMELINE.ko.md) |
| 설정 레퍼런스 | [docs/CONFIGURATION.ko.md](docs/CONFIGURATION.ko.md) |
| Web dashboard | [docs/DASHBOARD.md](docs/DASHBOARD.md) |
| External sinks | [docs/SINKS.md](docs/SINKS.md) |
| Zellij 계획 | [docs/ZELLIJ.md](docs/proposals/ZELLIJ.md) |
| Architecture와 개발 | [docs/ARCHITECTURE.ko.md](docs/ARCHITECTURE.ko.md) |
| Agent 간 협업 | [docs/COLLABORATION.ko.md](docs/COLLABORATION.ko.md) |

## 개발

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

## 라이선스

MIT OR Apache-2.0.

`apps/tend-macos/Resources/Assets.xcassets/AgentLogos`에 있는 서드파티 제품 로고는 각 소유자의 상표이며 이 라이선스에 포함되지 않습니다. [AgentLogos-NOTICE.md](apps/tend-macos/Resources/AgentLogos-NOTICE.md)를 참고하세요.

### Peek 전문 보기

`prefix + q`로 peek를 연 뒤 **`|`**를 누르면 현재 패널의 텍스트를 전체 화면으로 읽을 수 있습니다. `j/k` 또는 방향키로 스크롤하고, `PgUp/PgDn`, `Home/End`로 이동합니다. `n/p`는 다음/이전 패널, `r`은 새로고침, `|` 또는 `Esc`는 오버레이로 복귀, `q`는 종료입니다.

`Tab`은 저장된 응답·요청·recap과 **터미널 원문**을 전환합니다. 저장된 응답에는 수집 시 길이 제한이 있을 수 있습니다. 터미널 원문은 tmux가 보관 중인 스크롤 기록 전체를 표시하며, 이미 삭제된 기록은 복원하지 못합니다. 읽는 동안 내용은 고정되고 `r`로 갱신됩니다.

`tend peek --expanded`는 확대 보기로 바로 시작합니다. 기존 `prefix + |` 분할 바인딩은 변경하지 않습니다. 해당 키를 전문 보기로 바꾸려면 tmux 설정에 다음을 사용할 수 있습니다.

```tmux
bind-key | display-popup -B -E -w 100% -h 100% -x 0 -y 0 "tend peek --expanded"
```
