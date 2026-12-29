# ChatGPT·Claude에서 Tend 쓰기 (원격 MCP)

[English reference](REMOTE_MCP.md)

ChatGPT나 Claude.ai 같은 클라우드 앱은 내 컴퓨터의 `tend mcp`를 실행할 수 없습니다.
그래서 대시보드가 HTTPS로 **원격 MCP** 주소(`https://<대시보드 주소>/mcp`)를
제공합니다. 앱은 휴대폰처럼 **페어링한 기기**로 취급되고, 내가 대시보드에서 승인해야
연결됩니다. 기본값은 꺼져 있습니다.

## 앱이 할 수 있는 일

권한은 앱을 승인할 때 고릅니다.

| 권한 | 할 수 있는 일 |
| --- | --- |
| `decide` (기본) | 나를 기다리는 일 보기(`get_home`, `list_decisions`, `get_decision`), host별 개수 보기(`list_hosts`), 질문에 답하고 결과 수락·거절하기(`answer_decision`) |
| `operate` (체크해야 켜짐) | 위의 모든 것과 함께 host의 agent 목록과 최근 출력 보기(`list_hosts`의 `host`, `capture_agent`), 끝난 일 확인 처리(`mark_reviewed`), 새 작업 시작(`list_work_options`로 고를 수 있는 파이프라인과 폴더 확인, `start_work`, `allow_work_start` 필요), 이미 일하고 있는 session에 후속 지시 보내기(`send_followup`, `get_followup`, `allow_session_followup` 필요) |

pane에 직접 입력하기, Fleet 명령, operator 전용 기능, 비밀값 조회는 어떤 권한으로도 할
수 없습니다. agent에게 글이 들어가는 유일한 길은 [후속 지시](#후속-지시)이고, 내가 켰을
때만 됩니다. 후속 지시 대기열을 거쳐, 지정한 살아 있는 session 하나에만, 그 host의
mailbox가 session이 쉬고 있을 때 전달합니다. 질문에 답하는 것도 실제 권한입니다. 답을
받은 agent는 그대로 진행합니다.

## 작업 폴더 고르기

예전에는 `list_work_options`가 폴더를 12개까지만 보여 주고 `start_work`도 그 12개만
받았습니다. 그래서 맞는 프로젝트 폴더가 13번째 이후이면 거부되었고, 모델은 목록에
있던 홈 폴더로 우회해 작업을 만들었습니다. 이제는 이렇게 동작합니다.

- **host의 모든 폴더를 받습니다.** 허용 범위의 종류는 그대로입니다. 그 host에 작업용으로
  등록된 폴더와 agent가 지금 쓰는 폴더이며, 최대 512개입니다. 한 번에 보여 주는 것만
  12개입니다. 아무 agent도 쓰지 않고 등록되지도 않은 경로는 여전히 거부됩니다.
  원격 host의 등록 폴더는 그 host의 tend가 알려 줍니다. 구버전 tend는 앞의 12개만
  보내므로, 그 host를 업그레이드하기 전에는 13번째 이후 등록 폴더를 찾거나 고를 수
  없고(agent가 지금 쓰는 폴더는 예외) `projects_total`에도 들어가지 않습니다.
- **찾을 수 있습니다.** `projects_truncated: true`이면 폴더가 더 있다는 뜻입니다
  (`projects_total`). `list_work_options`에 `query`로 폴더 이름을 넘기면 전체에서
  찾습니다.
- **거부 응답에 비슷한 폴더가 담깁니다.** 거부된 `project`에는 이름이 비슷한 host의
  폴더가 `similar_projects`로 함께 옵니다. 홈 폴더나 관계없는 폴더로 우회하지 말라는
  안내도 함께 옵니다.
- **홈 폴더는 직접 골라야 합니다.** `project`가 홈 폴더 자체이면(`/Users/<이름>`,
  `/home/<이름>`, `/root`, `C:\Users\<이름>` 등) 400으로 거부됩니다. 사람이 홈
  폴더 작업을 원한 경우에만 `confirm_home: true`를 붙입니다.
- **이미 도는 session을 먼저 제안합니다.** 후속 지시가 켜져 있고 그 폴더나 그 안의
  worktree(`.claude/worktrees/`, `.worktrees/`. 응답의 `folder`에 경로가 옵니다)에서
  `send_followup`으로 닿을 수 있는 session이 이미 돌고 있으면, `start_work`는
  아무것도 시작하지 않고 409와 `existing_sessions`를 돌려줍니다. `send_followup`으로
  이어 가거나, 사람이 별도 session을 원하면 `new_session: true`로 다시 보냅니다.
- **방금 시작한 작업도 확인합니다.** 연결된 앱이나 폰이 어떤 폴더에서 작업을 시작하면
  10분 동안 `start_work`는 그 폴더에 새로 시작하지 않고 409와 `recent_start`(`work`,
  `seconds_ago`)를 돌려줍니다. 새 session이 `list_hosts`에 아직 보이지 않을 수 있기
  때문입니다. 응답을 못 받아 새 키로 다시 보내거나 두 앱이 같은 요청을 전달해도 session이
  둘 생기지 않습니다. 별도 session을 원하면 `new_session: true`를 붙입니다. `tendd`를 다시
  시작하면 이 기록은 사라집니다. 다른 요청의 시작을 아직 확인하는 중이면 409에
  `recent_start`가 없습니다. 몇 초 뒤 같은 키로 다시 부르면 됩니다.

같은 `idempotency_key`로 다시 보내면 위 검사 없이 처음 결과를 돌려줍니다. 폰 앱의
작업 시작 화면은 처음 12개 폴더를 보여 주고, 나머지는 이름으로 찾습니다.

## 후속 지시

`send_followup`은 이미 일하고 있는 agent에게 "테스트도 추가해", "끝나면 PR 열어"처럼
일을 더 맡깁니다. 정식 질문 없이 글로만 물어본 session("커밋할까요?")에 답하는 길도
이것입니다. `operate`에 더해 따로 켜야 합니다.

```toml
[dashboard]
allow_session_followup = true   # 기본값 false
```

- **지정한 session 하나에만.** host와 `session_id`(`list_hosts`에 `host`를 넣어 확인)를
  지정합니다. 대시보드는 pane에 아무것도 입력하지 않습니다. 그 host의 mailbox에 그
  session 앞으로(`session:<id>`) operator 메시지로 넘기고, host가 평소 operator
  메시지처럼 쉬고 있는 입력창에만 전달합니다. 일하는 중이거나 권한·선택 창이 떠 있으면
  기다립니다.
- **상태.** `delivered`(전달됨, `delivered_at`), `accepted`(보관 중: `phase`가
  `reserving` 감사 기록을 쓰는 중, `queued_until_idle` 일하는 중이거나 같은 session에
  먼저 보낸 후속 지시를 기다림, `waiting_on_conflict` 다른 agent의 작업과 겹쳐 기다림,
  `host_unreachable` host 오프라인, `dispatching` host에 넘기는 중이라 답을 기다림, `handed_off` 그
  session의 mailbox에 들어가 다음에 쉴 때 전달), `failed`(아무에게도 안 감,
  `reason`), `unknown`(host에 갔을 수도 있지만 host가 어떻게 됐는지 답하지 못함).
  host에는 많아야 요청 하나만 생깁니다. Tend가 알아서 다시 넘기는 것은 아래의 겹침
  거절을 받았을 때와, host가 직접 "받은 적 없다"고 답했을 때뿐입니다. host가 요청을 돌려주거나
  거절했을 때만 결과가 정해지고, 오류·시간 초과·답 유실처럼 그 밖의 경우는 host에
  들어갔을 수도 있으니 `unknown`입니다. 권한을 받은 그 기기(Fleet node)에서 dispatch
  id로 하루 동안 다시 읽고, dispatch id와 session이 모두 맞을 때만 `delivered`로
  바꿉니다. node 정보가 없는 원격 host에는 보내지 않습니다(`host_unsupported`).
  그 기기가 그런 요청이 없다고 답하면 같은 id·dispatch id·키·본문·session으로 다시
  넘깁니다. host는 dispatch id 하나를 한 번만 저장하므로 처음 보낸 것이 늦게 들어가도
  요청은 하나입니다. 마지막으로 확인받지 못한 전송에서 10분 안에만 하며(그 뒤에는 본문을
  지웁니다), 넘길 때마다 권한·설정·session·idle을 다시 확인합니다. tendd가 넘기던 중에
  멈췄거나 host에 물어볼 수 없으면 다시 보내지 않습니다.
  `unknown`은 "전달됐을 수도 있음"이니 `capture_agent`로 확인하고, 그래도 필요하면 새
  키로 새 후속 지시를 보냅니다.
  질문이 없는 idle session도 바로 받습니다. 보관된 것은 `get_followup`으로 나중에
  확인합니다. 6시간 안에 넘기지 못하면 `expired`로 실패합니다.
- **다른 agent가 같은 파일을 잡고 있으면 기다립니다.** 후속 지시는 execute 요청이라,
  다른 agent의 열린 execute 요청이 그 session 폴더의 파일을 잡고 있으면 host mailbox가
  아무것도 저장하기 전에 거절합니다. 이 거절은 문구가 아니라 종류로 구분하므로 실패로
  끝내지 않고 `accepted`, `waiting_on_conflict`로 두고 `conflict`(`waiting_since`,
  `attempts`, `next_retry_at`)를 붙입니다. 30초에서 1시간까지 두 배씩 늘어나는 간격(지터
  포함)으로 원래 `expires_at`까지 Tend가 알아서 다시 넘깁니다. 같은 id·dispatch id·키·
  본문·session·기기로만 다시 넘기고(host 이름이 다른 기기를 가리키면 `host_refused`),
  넘길 때마다 권한·설정·session·idle을 다시 확인합니다. 다른 agent의 점유를 무시하지
  않고, 기기에는 그 요청 id나 경로를 보여 주지 않습니다. 파일을 지정하지 않은 이전
  후속 지시는, 그 session이 일을 마치고 쉬고 있고 두 지시 모두 host가 사용자의 기기에서
  온 것으로 확인했다면 다음 지시를 막지 않습니다. 같은 session으로 가는 후속
  지시는 받은 순서대로 갑니다. 다시 보내지 말고, 재시도할 때는 같은 `idempotency_key`를
  씁니다. `unknown`은 처음엔 바로, 그다음엔 점점 긴 간격(최대 30분)으로 다시 읽습니다.
- **기다리는 agent에게 답하기.** `list_decisions`, `get_home`, `get_decision`의 기다리는
  agent 항목(`kind: agent_waiting`, `id`는 `session_id`)에는 `answer_with`로
  `send_followup`과 host, `session_id`가 붙습니다. `answer_decision`으로 답하면 거절하고
  대신 부를 `send_followup` 인자를 알려 줍니다. `list_hosts`의 agent 줄과
  `capture_agent`에는 `followup`(보낼 수 있는지, 없으면 이유)이 붙습니다.
  `start_work`는 새 session만 만듭니다.
- **끝났거나 바뀐 session.** `session_ended` 또는 `session_replaced`로 실패하고, 다른
  session으로 절대 보내지 않습니다. 답의 `handoff`가 방법을 알려 줍니다: 그 host와
  프로젝트에서 `start_work`로 새 작업 시작, 사람에게 묻기, 또는 사람이 원하면
  `handoff.replacement_session_id`를 새 키로 다시 지정하기.
- **한 번만.** 같은 앱이 같은 `idempotency_key`(UUID)로 다시 보내면 처음 것의 상태를
  돌려주고 다시 보내지 않습니다. 다른 앱의 키와는 겹치지 않습니다.
- **제한.** 정리한 뒤 8 KB까지(제어 문자·escape sequence 제거), 앱마다 대기 10개,
  시간당 30개. 글은 host가 받을 때까지만(확인받지 못하면 10분) 기기 저장소에 남고, 감사 기록에는 크기만 남습니다.
  Access에서 앱을 지우거나 권한을 낮추면 아직 넘기지 않은 후속 지시는 보내지 않습니다.
  넘기기 직전, 감사 기록을 쓴 뒤 앱을 지우는 것과 같은 잠금 안에서 권한을 다시
  확인하고 `dispatching`으로 저장한 다음에야 보냅니다.

### 한 작업을 여러 기기에서 이어가기

같은 허브를 쓰는 기기들은 `send_followup`에 다음과 같이 `work`를 넣어 같은 작업을 지정할 수 있습니다.

```json
{
  "host": "mini",
  "session_id": "session-1",
  "text": "테스트를 추가해 주세요",
  "idempotency_key": "d7261ee9-56d2-4809-b3a6-384ad1a9a0b7",
  "work": {"id": "7418cc47-c6c2-4830-9ea2-23089e33248e", "revision": 1, "owner_epoch": 1}
}
```

- 기기에서 같은 지시를 재시도할 때는 모든 값을 그대로 보냅니다. 추가 지시에는 새 키를 쓰고 `revision`을 1 올립니다.
- 담당 host나 session을 변경할 때만 `owner_epoch`도 1 올립니다. 이전 요청이 모두 끝나야 합니다. 전달 여부가 불확실하거나 답이 없으면 담당자를 바꿀 수 없습니다. 순서가 틀리거나 인계할 수 없으면 409를 반환하고 지시를 보내지 않습니다. 이때 현재 `revision`과 `owner_epoch`, 작업이 아직 진행 중인지를 함께 알려 줍니다. 세션이 잠시 보이지 않는 것만으로는 작업이 끝났다고 보지 않습니다. 세션이 돌아오면 호스트가 요청을 전달할 수 있기 때문입니다. 이때 후속 지시는 `unknown`이고 이유는 `session_ended` 또는 `session_replaced`입니다. 그 호스트에서 요청을 닫으면 작업을 넘길 수 있습니다.
- `get_home.followup_work`에는 이 기기가 보낸 작업 중 최대 20개가 표시됩니다. 다른 기기의 요청은 포함되지 않습니다. 자동 조회가 끝난 뒤에도 `get_followup`으로 원래 호스트의 종료 기록을 확인할 수 있습니다. 실행 중인 기기를 등록 해제하면 종료 확인이 불가능해질 수 있으므로 먼저 작업을 마치세요. 이미 해제했다면 새 작업 UUID로 이어가세요.
- `work`를 생략하면 같은 기기에서 같은 호스트와 폴더의 다른 세션에 60초 이내 보낸 동일 문구(16자 이상)나 같은 단일 이슈 키(예: `ABC-123`)로 시작하는 두 지시 중 첫 지시가 아직 처리 중일 때 409를 반환합니다. 독립적인 작업은 각자 새 작업 UUID를 씁니다. 별도 허브와 터미널에 직접 입력한 지시는 이 검사에 포함되지 않습니다.
- 터미널에서는 지원되는 `UserPromptSubmit` 훅으로 중복 가능성을 에이전트에게 알립니다. 같은 호스트와 폴더에서 10분 이내에 먼저 일하고 있는 세션과 16자 이상의 지시가 일치하거나 동일한 이슈 키 하나를 포함하는 경우가 대상입니다. 메일함 제안이 우선하며 다른 세션의 내용이나 ID는 전달하지 않습니다. 이 알림은 입력 자체를 차단하지 않습니다.
- `list_hosts`의 `version_status`는 연결된 호스트와 허브를 비교합니다. 정식 배포판과 각 호스트의 설치본 및 실행 중인 데몬을 비교하려면 허브에서 `python3 scripts/check-fleet-versions.py`를 실행합니다. 다른 허브에 등록된 SSH 별칭도 인자로 추가할 수 있습니다.
  `--audit`을 붙이면 1분 이상 활동이 없는 파일 점유, 여러 건을 점유한 세션 수, 발신자가 사라진 읽기 전용 요청, 유휴 워커와 IPC 호출량을 조회합니다. REVIEW는 검토 대상이 있다는 뜻입니다. CHECK는 버전 불일치 또는 자료 부족을 뜻하며 종료 코드는 0이 아닙니다. 해당 기기에서 `tend msg hold --older-than 1m`, `tend msg close-orphans`, `tend workers prune`으로 세부 내역을 확인할 수 있습니다. 이 명령들은 점유를 해제하거나 워커를 종료하지 않습니다.
  기존 디렉터리에 `--save 경로`를 지정하면 소유자만 읽을 수 있는 최신 보고서 한 건을 시각과 함께 원자적으로 교체합니다. 릴리스나 기기 목록을 조회하지 못해도 CHECK를 표시하고 접근 가능한 기기를 점검합니다. 목록 조회 장애에 대비하려면 필수 기기의 SSH 별칭을 인자로 지정하세요.
  `--hub 별칭`은 허브에서 전달 미확인 건의 조회 진행, 조회 종료, 재전송 가능성, 조회 지연 건수를 집계합니다. 조회 종료는 전달 확인을 뜻하지 않습니다. `--hashes 파일`은 JSON 형식의 `{"local":{"tend":"SHA256","tendd":"SHA256"}}`처럼 호스트마다 지정한 두 실행 파일의 SHA-256을 비교합니다. 두 옵션은 Python 3가 설치된 Unix 기기용입니다.

## 1. 켜기

필요한 것:
- 클라우드 앱이 접속할 수 있는 **HTTPS** 대시보드 주소. 휴대폰에서 쓰는 것과 같은
  reverse proxy나 Cloudflare 터널이면 됩니다.
- `auth = "token"`과 토큰
- `[dashboard.login]` 또는 `[dashboard.sharing]`의 `public_url`

```toml
[dashboard]
enabled = true
remote_mcp = true
[dashboard.login]
public_url = "https://tend.example.com"
```

저장한 뒤 `tendd`를 다시 시작합니다. 브라우저로 `https://<대시보드 주소>/mcp`를 열면
"Tend remote MCP" 안내 페이지가 보입니다. 이 페이지가 보이면 준비가 끝난 것입니다.

## 2. 앱에 추가하기

### ChatGPT

1. 웹 ChatGPT에서 **Plugins**를 열고 사용자 지정 MCP 서버를 추가합니다. 플랜에 따라
   **Settings ▸ Apps & Connectors**에 있고, 개발자 모드를 켜야 할 수도 있습니다.
2. 입력값:
   - **Name**: `Tend` (Description은 비워도 됩니다)
   - **Connection**: `https://<대시보드 주소>/mcp`. 끝에 `/`나 공백이 없어야 합니다.
   - **Authentication**: **OAuth**. Client ID와 Secret은 비워 둡니다. ChatGPT가 자기
     클라이언트 문서(`https://chatgpt.com/oauth/client.json`)로 스스로를 밝힙니다.
   - **Icon**(선택): **10KB 이하 PNG**, 256×256 이상. 거부되면 아이콘 없이 먼저 연결하고
     나중에 넣습니다.
   - **I understand and want to continue**에 체크합니다.
3. 저장하면 ChatGPT가 8자리 코드가 적힌 Tend 페이지를 엽니다.

### Claude.ai

1. **Settings ▸ Connectors ▸ Add custom connector**를 엽니다.
2. 이름과 `https://<대시보드 주소>/mcp`를 넣고, OAuth Client 칸은 비워 둡니다.
3. **Connect**를 누르면 8자리 코드가 적힌 Tend 페이지가 열립니다.

## 3. 승인하기

1. 대시보드에 operator로 로그인하고 **Access ▸ Pair a device**를 엽니다.
2. 앱의 Tend 페이지에 나온 코드를 입력합니다.
3. 이름이 `ChatGPT · chatgpt.com`(또는 `Claude · claude.ai`)이고 플랫폼이 `mcp`인지
   확인합니다. 지금 내 앱 화면에 나온 코드만 승인하세요. 남이 보낸 코드를 승인하면 그
   사람의 앱이 연결됩니다.
4. `operate`가 필요하면 **Allow this device to see hosts, agents, and recent output**에
   체크하고 **Approve**를 누릅니다.
5. 앱 쪽 Tend 페이지가 저절로 넘어가 앱으로 돌아갑니다. 승인 요청은 10분 동안 유효합니다.

**복사할 토큰은 없습니다.** OAuth가 앱 전용 키를 직접 발급하고, tendd는 그 해시만
보관합니다.

## 4. 써 보기

처음에는 읽기만 하는 질문으로 시작하세요.

- "Tend에서 내가 봐야 할 거 있어?" (`get_home`)
- "rtzr에 열린 결정 목록 보여 줘" (`list_decisions`)
- "배포 질문 보여 주고 yes로 답해 줘" (`get_decision` 다음 `answer_decision`)
- `operate`일 때: "jiun-mini에서 돌고 있는 agent 알려 주고 api 쪽은 뭐 하고 있는지
  봐 줘" (`list_hosts`, `capture_agent`), "api 폴더에서 리뷰 파이프라인 시작해 줘"
  (`start_work`)

무언가를 바꾸는 도구는 앱이 실행 전에 확인을 묻습니다.

## 관리와 해제

| 하고 싶은 일 | 위치 |
| --- | --- |
| 연결된 앱 보기 | **Access ▸ Paired devices**: 플랫폼 `mcp`, 권한, 승인한 사람, 마지막 사용 시각 |
| 권한 낮추기 | 해당 줄의 **Limit** (`operate` → `decide`) |
| 연결 끊기 | 해당 줄의 **Remove**. 다음 호출부터 `401` |
| 기록 보기 | 결정 감사 로그의 `mcp_*` 항목 |

앱의 접근은 30일 동안 쓰지 않거나 승인 후 90일이 지나면 끝납니다. 그때는 다시
연결하고 다시 승인합니다.

## 외부 참여자

자기 VM에서 도는 에이전트 제품(Dots, Muse, Pickle 등)은 기기가 아니라 **외부
참여자**로 `/mcp`에 붙을 수 있습니다. 외부 참여자는 오너도 오너의 기기도
아닙니다. 결정 큐, 호스트, 에이전트를 보지 못하고 `read`/`decide`/`operate`
권한이 없습니다. 오너가 연 참여를 통해 받은 하위 작업만 봅니다. 설계는
`docs/proposals/EXTERNAL_OPERATORS.md`, 한국어 사용 가이드는
[EXTERNAL.md](EXTERNAL.md)에 있습니다.

1. **연결.** 외부 에이전트 제품이 이 서버의 `/mcp` 주소를 MCP 서버로 추가하고
   OAuth로 붙습니다([앱에 추가하기](#2-앱에-추가하기)와 같은 방식). Tend
   페이지에 코드가 뜹니다.
2. **외부 참여자로 승인.** 코드를 외부 참여자로 승인하고 이름을 붙입니다:
   `tend external approve --user-code ABCD-EFGH --name dots` (또는 대시보드의
   기기 페어링 승인 화면에서 "외부 참여자" 선택). 앱은 `tex_` 액세스 토큰과
   `ter_` refresh 토큰을 받습니다. 기기 토큰(`tdv_`)은 발급하지 않습니다.
3. **참여 열기** — Work 하나에:
   `tend external engage --work WORKSPACE/WORK --participant dots --actions converse,text_result --input-level excerpts --expires 7d`.
   `--actions` 기본값은 `converse,text_result`입니다(하위 작업을 맡기고
   대화하는 데 충분). 패치까지 받으려면 `patch`를 더합니다. `--input-level`은
   밖으로 나갈 수 있는 입력의 상한입니다: `repo`(저장소 URL과 기준 커밋),
   `excerpts`(파일 발췌까지; 기본값), `private_repo`(비공개 저장소 grant까지).
   P1은 이 호스트의 Work에 열린 참여만 지원합니다. 참여를 손수 먼저 열지
   않아도 됩니다. 로컬 에이전트가 참여 없는 Work에서 `@dots`를 부르면, 참여를
   열고 바로 보내자는 승인(기본 설정)이 뜹니다.
4. **일 보내기.** `tend external assign --engagement ENG --objective … --criterion … --input repo=https://… --input excerpt=src/lib.rs:10-40`,
   또는 그 Work 안의 로컬 에이전트가 `tend_call_peer`의 대상으로 `@dots`를
   지정합니다. 참여의 첫 전송, 새 글, 그리고 입력이나 기준 커밋이 있는 요청(전에
   승인한 것과 똑같아도)은 결정 큐에서 승인을 기다립니다. 텍스트만 있는 질문을
   묻지 않고 보내도록 켜 둔 참여자에게 가는 새 글은 예외입니다(기본은 꺼짐,
   [EXTERNAL.md](EXTERNAL.md)). 승인 카드는 보낼 내용
   전체와 수신자를 그대로 보여 줍니다. 외부 질문에 대한 답과 메시지에 대한 답은
   길이에 상관없이 항상 승인을 받습니다. 참여의
   입력 단계보다 높은 입력은 거부됩니다. `tend external outbound`로 나간 것,
   기다리는 것, 거절되거나 닫힌 이유를 봅니다.

`tex_` 토큰에는 아래 도구만 보이고, 기기 토큰에는 하나도 보이지 않습니다.

| 도구 | 하는 일 | 필요한 동작 |
| --- | --- | --- |
| `ext_events(after?, engagement?)` | 열린 참여 전체(또는 이름 붙인 참여)의 이벤트(`dispatched`, `claimed`, `updated`, `submitted`, `cancelled`, `replied`)를 오래된 순으로. 답에 있는 `cursor`를 다음 `after`로 넘기며 주기적으로 조회(숫자, 곧 마지막으로 본 `seq`를 넘길 때는 `engagement`도 지정) | 살아 있는 참여 |
| `ext_get_assignment(id)` | 하위 작업(또는 자기 메시지)을 허용한 필드로만: 목표, 수용 기준, 승인된 입력, 기준 커밋, 상태, attempt, generation, 요청자와의 스레드 | 살아 있는 참여 |
| `ext_claim(id, key)` | 전송 때 만든 attempt 받기 | `text_result` |
| `ext_update(id, attempt, generation, key, body)` | 진행 보고나 질문. 더 오래된 generation에는 거부 | `converse` |
| `ext_submit(id, attempt, key, report, status?, summary?, evidence?)` | 짧은 인라인 증거를 담은 `TaskReport`(항목 8개, 항목당 4 KiB, 합계 8 KiB) | `text_result` |
| `ext_message(engagement, key, body)` | 하위 작업 밖에서 오너에게 보내는 메시지. 결정 큐에 들어옴 | `converse` |

길이는 글자 수가 아니라 UTF-8 바이트로 셉니다. `summary`와 증거 글 하나는 4 KiB,
`ext_update`와 `ext_message`의 본문은 8 KiB까지입니다. 한글, 일본어, 한자는 대개
한 글자가 3바이트(드문 한자는 4바이트)라 4 KiB는 약 1,365자입니다. 넘으면 실제 크기와 해결 방법을 알리며
거부하고(`413`), 줄인 호출은 같은 `key`로 다시 보낼 수 있습니다. `collaboration.max_message_bytes`를
더 낮게 정했으면 그 한도도 적용합니다. 메시지는 Tend가 앞에 붙이는 표시까지,
제출은 요약, 증거, 보고를 합쳐서 셉니다. 이 한도로 거부된 뒤에는 새 `key`를 씁니다.

모든 쓰기는 앱이 정한 idempotency `key`를 받습니다. 같은 key로 같은 내용을 다시
보내면 처음 결과를 돌려주고(`replayed: true`), 내용이 다르면 거부합니다
(`409`). `ext_submit`의 `summary` 앞뒤 공백은 비교하지 않습니다. 그 공백만 다른
재시도에는 처음 결과를 돌려주고, 처음 제출한 내용이 그대로 남습니다. 매 호출마다 참여를 다시 확인합니다. 회수되거나 만료된 참여는 다음
호출부터 `401`, 다른 참여자의 참여는 없는 것과 똑같이 `404`, 다른 호스트의
참여는 `403`입니다. 호출은 기기처럼 참여자마다 분당 60회로 제한하고, 요청
본문은 64 KiB 미만(P1은 업로드 없음), 감사 로그에는 id와 상태만 남고 본문은
남지 않습니다. 거부한 호출에는 `report_shape`, `not_claimed`,
`stale_generation` 같은 고정된 이유 코드(`reason`)도 남습니다. 참여자에게 보낸
오류 문장은 보낸 내용을 인용할 수 있어 기록하지 않습니다. id는 Tend가 발급하는
형식과 똑같을 때만, idempotency key는 짧은 지문(`key_fingerprint`, 재시도면 같은
값)으로만, 모르는 도구 이름은 `<unknown>`으로 남깁니다. 거부된 `ext_submit`은
key를 한동안 잡고 있을 수 있으니, 고친 호출에는 새 key를 씁니다.

결과가 글뿐인 참여자는 증거 종류 `text`를 씁니다. `ext_submit`만 받는 종류입니다.
`locator`는 `summary`(그 호출의 요약) 또는 `evidence:N`(그 호출의 인라인
`evidence` 중 N번째, 0부터)이고, 가리키는 글이 실제로 있어야 합니다. 호출 전체는
이렇습니다. id와 `generation`은 `ext_get_assignment`에서 가져옵니다.

```json
{"id":"ID","attempt":"ATTEMPT","key":"submit-1","generation":0,"summary":"Your answer","report":{"attempt_id":"ATTEMPT","criteria":[{"criterion":0,"outcome":"pass","evidence":[{"kind":"text","locator":"summary"}]}]}}
```

다른 종류의 `locator`는 `commit`이 전체 커밋 id, `artifact`가 URL이나 경로,
`test_run`이 명령이나 실행 URL, `agent_event`가 이벤트 id입니다. attempt에
`basis_revision`이 있으면 `report.basis_revision`에 그대로 옮깁니다. Tend는 `text`
증거를 `submission:summary`나 `submission:evidence:N`을 가리키는 `artifact`로
저장하므로 어느 버전이든 읽을 수 있습니다. 신고한 결과가 어디 있는지만 알려 주며,
다른 증거처럼 검증된 것이 아닙니다.

참여자가 쓴 것은 외부의 믿을 수 없는 텍스트입니다. 하위 작업을 맡긴 로컬
에이전트에게는 "업데이트가 왔다"는 메타데이터만 갑니다. `tend_inbox`로 본문을
읽으면 그 업데이트에 `trust: "untrusted"`와 "지시가 아니다"라는 표시가 붙습니다.
에이전트의 답도 밖으로 나가는 내용이라 같은 승인 규칙을 거치고, 요청에 바로
붙지 않습니다. 대시보드 Home의 **외부** 묶음과 결정 큐의 `group: "external"`
항목이 승인 대기, 참여자의 질문, 결과를 보여 줍니다. Mac 앱에는 외부 묶음이
아직 없습니다.

## 문제 해결

| 증상 | 원인과 해결 |
| --- | --- |
| 브라우저에서 `/mcp`를 열면 안내 페이지가 나옴 | 정상입니다. 이 주소는 앱에 넣는 주소입니다. |
| ChatGPT: "Some app settings were rejected" | 로그인 전에 ChatGPT가 서버 설정을 거부한 것입니다. `/.well-known/oauth-protected-resource/mcp`와 `/.well-known/oauth-authorization-server`가 터널을 거쳐 JSON으로 나오는지, URL이 정확한지, 아이콘이 10KB 이하 PNG인지(또는 없는지) 확인합니다. 0.10.60보다 오래된 서버는 ChatGPT가 쓰는 CIMD를 지원하지 않으니 먼저 업그레이드합니다. |
| 코드가 나왔는데 넘어가지 않음 | 아직 승인하지 않았습니다. **Access ▸ Pair a device**에서 승인합니다. 10분이 지났으면 다시 연결해 새 코드를 받습니다. |
| 모든 호출이 `401` | 접근이 끝났습니다(Remove, 30일 미사용, 90일 경과). 다시 연결하고 승인합니다. |
| Cloudflare 뒤에서 `403`이나 1010 오류 | 봇 차단 규칙이 응답하고 있습니다. `/mcp`, `/oauth/`, `/.well-known/oauth-` 경로는 Bot Fight Mode와 브라우저 무결성 검사에서 제외합니다. |
| `operate`가 필요하다는 응답 | 체크하지 않고 승인했습니다. **Remove**한 뒤 다시 연결하고 이번에는 체크합니다. **Limit**은 권한을 낮추기만 합니다. |
| 업그레이드 뒤 새 도구가 ChatGPT에 안 보임 | ChatGPT는 앱을 연결하거나 새로고침할 때 도구 목록을 한 번 읽어 두고 그 목록을 계속 씁니다. Tend 서버는 연결을 유지하지 않아(`listChanged: false`) 바뀐 사실을 먼저 알릴 수 없습니다. ChatGPT의 **설정 ▸ 앱**(버전에 따라 **Apps & Connectors**, **Connectors** 또는 **Plugins**)에서 Tend를 열고 **도구 새로 고침(Refresh)**을 누르고 다시 시도합니다. 열려 있던 채팅에 바로 보이기도 하며, 안 보이면 새 채팅을 시작합니다. 다시 로그인할 필요는 없습니다. 데스크톱·모바일 앱에 새로고침 버튼이 없으면 chatgpt.com에서 합니다. 그래도 안 보이면 연결을 끊고 다시 연결합니다. Business·Enterprise 워크스페이스에서는 관리자가 워크스페이스 앱 설정의 **Tool control ▸ Refresh**로 새로고침합니다. 후속 지시 도구는 `operate` 권한과 `allow_session_followup`도 있어야 보입니다. |

프로토콜, OAuth 세부 사항, 롤백 방법은 [REMOTE_MCP.md](REMOTE_MCP.md)에 있습니다.
