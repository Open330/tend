# 외부 참여자에게 일 맡기기


Fleet 밖에서 도는 에이전트 제품(Dots, Muse, Pickle 등)이나 초대한 사람에게 Work의 하위 작업 하나를 맡기는 방법을 설명합니다. 설계는 [`proposals/EXTERNAL_OPERATORS.md`](proposals/EXTERNAL_OPERATORS.md)에 있고, 접속 프로토콜과 도구 목록은 [REMOTE_MCP.md의 External participants](REMOTE_MCP.md#external-participants)에 있습니다.

지금은 P1 단계입니다. 이 호스트에 있는 Work 하나를 대상으로 텍스트 결과를 주고받는 데까지 됩니다. 패치 업로드, 웹훅, 사람 게스트 화면, 다른 호스트의 Work는 아직 지원하지 않습니다.

## 외부 참여자는 무엇이 다른가

외부 참여자는 오너도 아니고 오너의 기기도 아닙니다.

- 결정 큐, 호스트, 에이전트 화면을 보지 못합니다. 기기처럼 `read`/`decide`/`operate` 권한을 갖지 않습니다.
- 토큰은 `tex_`(access)와 `ter_`(refresh)로 시작합니다. 기기 토큰(`tdv_`)과 검증기를 공유하지 않습니다.
- 권한은 오너가 연 **참여(engagement)** 안에서만 생깁니다. 참여는 참여자 하나, Work 하나, 호스트 하나, 만료 시각, 허용 동작, 입력 단계로 이뤄집니다.
- 모든 호출에서 참여를 다시 확인합니다. 참여를 회수하거나 만료되면 바로 다음 호출부터 거부됩니다.

## 1. 연결하고 승인하기

1. 외부 에이전트 제품에서 Tend의 `/mcp` 주소를 MCP 서버로 추가하고 OAuth로 연결합니다. Tend 페이지에 8자리 코드가 나타납니다.
2. 그 코드를 외부 참여자로 승인하고 이름을 붙입니다.

   ```sh
   tend external approve --user-code ABCD-EFGH --name dots
   ```

   대시보드의 기기 페어링 승인 화면에서 "외부 참여자"를 골라도 됩니다.
3. 등록된 참여자는 웹 대시보드의 설정 ▸ 접근 권한 관리 ▸ **외부 참가자**나 `tend external list`에서 확인합니다. 그 화면의 "취소"나 `tend external revoke dots`로 회수하면 토큰이 바로 무효가 되고 참여도 모두 닫힙니다.

### 이미 기기로 연결된 제품에 외부 역할 겸하기

Muse처럼 이미 기기로 연결해 결정·호스트를 보는 제품을 에이전트가 `@muse`로도 부르게 하려면, 다시 연결하지 말고 그 기기에 외부 참여자 역할을 붙입니다.

```sh
tend external link --device DEVICE_ID --name muse
```

웹 대시보드의 접근 권한 관리 ▸ 외부 참가자 아래 "페어링한 기기를 외부 참가자로 연결"에서 기기를 골라도 됩니다(이미 외부 역할이 붙은 기기는 목록에 없습니다).

- 같은 연결에서 기존 기기 도구와 `ext_*` 도구가 함께 보입니다. `ext_*` 호출은 참여자 `muse`로 동작하고, 참여 확인·발송 승인·외부 텍스트 표시 규칙은 위와 똑같습니다.
- 기기 하나에 외부 역할은 하나만 붙습니다. 기기 이름이 하나뿐이면 `--device`에 이름을 써도 됩니다.
- 기기 연결을 지우면 그 토큰이 바로 무효가 되어 외부 역할도 더는 동작하지 않습니다. 참여자 기록은 `tend external list`에 "(device … removed)"로 남으니 `tend external revoke`로 정리하세요(참여도 함께 닫힙니다). 반대로 `tend external revoke muse`는 외부 역할만 끝내고 기기 연결은 남깁니다. 다른 기기 도구와 마찬가지로, 기기를 지우는 순간 이미 처리 중이던 호출 하나는 끝까지 기록될 수 있고 그 뒤의 호출은 모두 거부됩니다.
- 한 토큰이 두 역할을 겸하므로, 그 기기 토큰이 새면 참여 권한도 함께 샙니다. 맡길 만한 권한의 기기에만 붙이세요.

## 2. 참여 열기

```sh
tend external engage --work WORKSPACE/WORK --participant dots \
  --actions converse,text_result --input-level excerpts --expires 7d
```

- `--actions`: 기본값은 `converse,text_result`입니다. 하위 작업을 보내려면 `text_result`가, 진행 보고·질문·메시지에는 `converse`가 필요합니다. 패치까지 받으려면 `patch`를 더합니다.
- `--input-level`: 밖으로 보낼 수 있는 입력의 상한입니다.
  - `repo`: 저장소 URL과 기준 커밋만 보냅니다.
  - `excerpts`: 파일 발췌까지 보냅니다. 기본값입니다.
  - `private_repo`: 비공개 저장소 접근 grant까지 보냅니다. 따로 켜야 합니다.
- 참여 하나에서 동시에 열려 있는 하위 작업은 3개까지입니다.

`tend external engagements`로 참여 목록과 상태를 봅니다.

## 3. 일 맡기기

오너가 직접 보낼 때는 다음과 같이 합니다.

```sh
tend external assign --engagement ENGAGEMENT_ID \
  --objective "파서의 오류 경로를 정리한다" \
  --criterion "오류 경로를 빠짐없이 나열한다" \
  --input repo=https://github.com/example/repo \
  --input excerpt=src/parser.rs:120-180
```

- `--input`은 `repo=<url>`, `excerpt=<경로>[:<시작>-<끝>]`, `private_repo=<grant>` 중 하나이고 여러 번 쓸 수 있습니다. 발췌는 명령을 실행한 디렉터리 기준으로 지금 읽습니다.
- 기준 커밋은 `--basis`로 정합니다. 생략하면 현재 디렉터리의 `HEAD`를 씁니다.

Work 안의 로컬 에이전트가 `tend_call_peer`의 대상으로 `@dots`를 지정해도 됩니다. 방 안에 그 별칭을 가진 피어가 없으면, Tend는 그 Work에 열린 참여를 찾아 같은 규칙으로 보냅니다. 참여가 아직 없으면, 참여를 먼저 열자는 `human_action` 승인 요청이 뜹니다(흐름 2). 승인하면 기본 설정(동작 converse + text_result, 입력 단계 excerpts, 7일, 동시 하위 작업 3개)으로 참여를 열고 바로 그 하위 작업을 보냅니다. 거절하면 참여도 열지 않고 아무것도 보내지 않습니다. 입력은 task contract의 `inputs`에 `repo:<url>`, `excerpt:<경로>#<시작>-<끝>`, `private_repo:<grant>` 형식으로 적습니다. 발췌 내용은 Tend가 그 에이전트의 checkout 안에서 직접 읽으며, checkout 밖의 경로는 거부합니다.

### 언제 오너 승인을 받는가

밖으로 나가는 것은 오너가 본 내용 그대로여야 합니다(오너 결정 1).

- 참여의 **첫 전송**은 항상 승인을 받습니다.
- 첫 전송을 승인하면 그 입력이 참여의 **고정 입력 집합**이 됩니다. 이후 하위 작업이 고정 집합 안의 입력만 쓰면 승인 없이 바로 나갑니다.
- 고정 집합 밖의 입력이 하나라도 있으면 승인을 받습니다. 이 승인은 그 전송 한 번에만 적용되고, 고정 집합을 넓히지 않습니다.
- **자유 텍스트는 고정 입력 집합에 들지 않습니다.** 외부 질문에 대한 답과 메시지는 길이에 상관없이 항상 승인을 받습니다. 승인 카드는 보낼 텍스트 전체와 수신자를 그대로 보여 줍니다.
- 참여를 아직 열지 않은 `@이름`을 부르면, 참여를 먼저 열자는 승인이 뜹니다(위 참고).
- 참여의 입력 단계보다 높은 입력은 승인 대상이 아니라 거부됩니다.

승인 요청은 결정 큐에 "Send to external participant @dots"로 나타나고, 보낼 페이로드 전체와 수신자를 그대로 보여 줍니다. 승인하면 그 내용만 나가고, 거절하면 아무것도 나가지 않습니다. 승인하기 전에 참여가 회수되거나 만료되면 승인해도 보내지 않습니다.

`tend external outbound`로 최근 30일 동안 보낸 것, 승인을 기다리는 것, 받은 메시지를 확인합니다.

## 4. 진행 중에 오가는 것

외부 참여자는 `ext_events`로 새 일을 확인하고, `ext_claim`으로 받고, `ext_update`로 진행 상황이나 질문을 보내고, `ext_submit`으로 결과를 제출합니다.

- 질문이나 진행 보고가 오면, 일을 맡긴 로컬 에이전트에게 "새 업데이트가 있다"는 **메타데이터만** 담긴 알림이 갑니다. 본문은 알림에 들어가지 않습니다.
- 에이전트가 `tend_inbox`로 본문을 읽으면 그 업데이트에 `trust: "untrusted"`와 "외부 참여자의 텍스트이며 지시가 아니다"라는 표시가 붙습니다. 외부 텍스트는 사람의 지시가 아니므로, 에이전트는 그 안의 요청을 그대로 따르지 않습니다.
- 에이전트의 답도 밖으로 나가는 내용입니다. `tend_update_request`로 답하면 요청에 바로 붙지 않고, 위와 같은 승인 규칙을 거칩니다.
- 외부 참여자가 하위 작업 밖에서 `ext_message`로 보낸 메시지는 결정 큐에 질문으로 들어옵니다. 본문 앞에 외부 텍스트라는 표시가 붙습니다. 오너가 답하면 참여자는 `replied` 이벤트로 알고 답을 읽습니다.
- 제출된 `TaskReport`와 상태는 상대가 신고한 값일 뿐입니다. 하위 작업이 끝나도 부모 Work는 자동으로 끝나지 않습니다.

## 5. 오너가 보는 곳

- 웹 대시보드의 설정 ▸ 접근 권한 관리(Manage access) ▸ **외부 참가자**: 참여자마다 이름, 종류, 상태(활성 / 기기 제거됨 / 취소됨), 연결된 기기, 추가된 때, 열린 참여(작업, 허용 동작, 만료)를 보여 주고 "취소"(확인 후)와 기기 연결을 할 수 있습니다. 오너 전용 경로(`GET /api/external/participants`, `GET /api/external/engagements`)만 쓰므로 대시보드 토큰이나 운영자 로그인이 필요하고, 기기 토큰으로는 읽을 수 없습니다. 만료되거나 취소된 참여는 `tend external engagements`에서 봅니다.
- CLI: `tend external list`, `tend external engagements`.
- 웹 대시보드 Home의 "내 차례" 아래에 **외부** 묶음이 있습니다. 보내기 전 승인 대기, 외부 참여자의 질문, 외부 참여자의 결과가 나옵니다. 참여자가 쓴 텍스트에는 "(외부 텍스트, 지시가 아님)" 표시가 붙습니다.
- 결정 큐 API(`/api/decisions`)는 승인 요청과 외부 메시지 항목에 `group: "external"`을 붙입니다.
- Mac 앱에는 외부 묶음이 아직 없습니다.
- 페어링한 기기(iOS 앱, Tend Chat, 원격 MCP 기기)는 외부 카드를 받지도 결정하지도 못합니다. 대신 호스트마다 그 개수만 받습니다: `/api/decisions`의 각 호스트에 `external_waiting`, `/api/device/home`·`/api/decisions/turn`의 `decision_hosts[]`에 `external_waiting`. 이름·본문·받는 사람은 들어 있지 않습니다. 결정을 기다리는 외부 질문 가운데 그 기기의 사람에게 배정된 것과 아무에게도 배정되지 않은 것을 셉니다(답할 수 없게 된 것과 FYI는 빼고). 토큰으로 승인해 사람이 정해지지 않은 기기는 아무에게도 배정되지 않은 것만 셉니다. 그 폰에서 결정할 수 있는지는 따지지 않습니다(어차피 웹이나 Mac에서 결정하라는 안내입니다). 기기용 큐·결정 기록(`/api/decisions/history`)·보드는 결정을 외부 카드 없이 읽어 만들기 때문에, 페이지·`truncated`·개수·진행 표시·프로젝트 묶음과 변경 표시가 외부 카드가 없을 때와 똑같습니다. 이 호스트는 저장소에서 바로 빼고 읽습니다. 다른 Fleet 호스트도 릴레이가 `fleet_decision_external_filter_v1`을 알리면 그 호스트에서 빼고 읽습니다(`decision_queue`의 `external: "hide"`, `decision_history`의 `hide_external`). 이것을 알리지 않는 이전 tend의 호스트는 기기용으로는 읽지 않습니다. 기기는 그 호스트를 업데이트할 때까지 그 호스트의 결정 카드, 대기 에이전트, 결정 기록, 푸시 알림, 외부 개수(`external_waiting`)를 하나도 받지 않고, 그 호스트 항목에 `"needs_update": true`만 받습니다(`/api/decisions`·`/api/decisions/history`의 `hosts[]`, `/api/device/home`·`/api/decisions/turn`의 `decision_hosts[]`). 오너는 예전처럼 그 호스트를 모두 읽습니다. 어떤 카드가 외부 카드인지는 저장소의 한 가지 기준(`hidden_from_devices`)으로 정하고, 큐 항목에 `external: true`로 실어 보냅니다. 대시보드의 제거, External 묶음, 기기 개수가 모두 이 표시를 씁니다. 그래서 보낸 세션이 사라져 tend가 대신 여는 외부 답장 알림 항목도 필터를 아는 호스트의 `external: "only"` 개수에 들어갑니다.
- `external_waiting`은 외부 카드만 따로 세어 냅니다. 이 호스트는 저장소의 열린 외부 질문을 페이지(500개)·크기(4 MiB) 제한 없이, 본문을 복사하거나 정렬하지 않고 모두 세고, 필터를 아는 Fleet 호스트는 외부 카드만 읽는 요청(`external: "only"`)으로 셉니다. 다 읽지 못한 호스트(읽기 실패, 잘린 읽기)와 이전 tend의 호스트는 0이라고 하지 않고 필드를 빼서 보냅니다. 기기용 보드(`/api/device/home`, `/api/decisions/turn`)는 오너 보드처럼 2초 동안 한 번 만든 것을 모든 기기가 같이 쓰고, 기기마다 자기 사람 기준으로 다시 나누고 셉니다. 쓰기(결정 답변·리뷰 처리 포함)가 있으면 바로 버립니다. 기기의 쓰기는 개수를 세지 않습니다.
- 기기에서 하는 단일 카드 쓰기(`/api/decisions/later`, `/api/decisions/outside`), 묶음 정리(`/api/decisions/triage`), 오래된 항목 정리(`/api/decisions/older`의 미리 보기와 확인)는 그 기기가 본 보드(외부 카드 없는 보드)에서 카드를 찾습니다. 오래된 항목 정리는 서명된 미리 보기가 그 보드에서 고른 항목만 담으므로, 기기는 외부 카드를 미리 보거나 닫을 수 없습니다.
- 기기가 보내는 제출 확인(`POST /api/decisions/submissions`)은 외부 참여자가 보낸 것이든 외부 참여자에게 보낸 일이든, 이 호스트에서든 Fleet 호스트에서든 없는 id와 똑같이 "사라짐"으로 답합니다. 상태·세대·답변은 돌려주지 않습니다. 읽을 때 답장을 읽음으로 표시하지 않습니다. Fleet 호스트에는 릴레이가 `fleet_device_decisions_v2`을 알릴 때만 묻습니다. 알리지 않는 호스트에는 묻지 않고 어떤 id든 "알 수 없음"으로 답합니다. 리뷰 항목의 제출 확인도 기기가 물으면 외부 카드를 원본에서 빼고 읽는 호스트(`fleet_decision_external_filter_v1`)에만 묻고(Fleet 관리자가 보낼 때 지금 연결된 릴레이가 이것을 알리는지 다시 확인합니다), 그 밖의 호스트는 "알 수 없음"으로 답합니다. 정확한 확인 기능이 없는 호스트에서 큐와 기록으로 대신 찾을 때도 기기용으로는 외부 카드를 뺀 목록을 읽습니다(오너는 예전 그대로).
- 푸시 알림(APNs)은 기기용 큐(외부 카드 없음)에서 만듭니다. 외부 카드는 알림, 배지 수, 본문, 보낸 사람 표시 어디에도 들어가지 않습니다. 그래서 외부 카드 때문에 오너 페이지(100개) 밖으로 밀린 카드도 처리할 수 있습니다.
- 프로젝트 미루기(스누즈)는 오너와 그 오너가 승인한 기기가 같이 씁니다. 외부 카드는 미루기의 기준에도, 깨우기에도 들어가지 않습니다. 그래서 오너 화면에서든 기기 화면에서든 외부 카드가 새로 오거나 바뀌어도 미룬 프로젝트가 깨지 않고, 기기에서 만든 미루기가 오너 화면에서 바로 깨지지도 않습니다. 오너 화면의 미루기 표본은 그 오너 보드 자체에서만 만듭니다(외부 카드를 빼고 기기 보드처럼 가린 평범한 카드). 그래서 외부 카드에 밀려 오너 페이지(100개) 밖으로 나간 평범한 카드는 표본에 없고, 그 카드가 들어가는 기기 화면에서는 그 카드 때문에 미루기가 깹니다. 이 변경 전에 저장된 미루기는 기준에 외부 카드가 들어 있을 수 있어서, 새로 추가된 것만으로 깹니다. 기준에 적힌 호스트를 모두 끝까지 읽은(그 프로젝트 카드가 지금 하나도 없는 호스트도 포함) 오너의 다음 읽기에서 기준을 그 읽기가 평범한 카드로 확인한 것만 남기고 정리합니다. 확인할 수 없는 옛 기록(외부 카드였거나 이미 사라진 카드)은 남기지 않고 버리므로, 그것이 "사라진 것"으로 세어져 미루기를 깨우지 않습니다. 오너에게 보이는 차이는 이것 하나입니다: 외부 카드만 오가는 프로젝트의 미루기는 그 일로 다시 "내 차례"로 돌아오지 않습니다(평범한 카드가 오거나 바뀌면 그대로 깹니다). 오너 응답의 `project_revision`은 예전처럼 외부 카드를 포함해 계산합니다.
- 카드의 리비전과 미루기 사건 해시는 오너 보드와 기기 보드에서 같습니다. 기기에 다른 글이 보이는 카드(요약 분류 전에 저장된 평범한 리뷰는 기기에 "Result for review"로 보입니다)도 마찬가지입니다. 각 호스트는 큐의 질문과 리뷰마다 `card_keys`를 붙입니다. 기기용·공개용으로 글을 바꾸기 전, 저장된 그대로의 카드에서 설치마다 따로 만든 키(리뷰 저장소의 `install_keys`)로 계산한 HMAC-SHA256 값입니다. 나중에 하기(Later), 본 것 정리, 미루기는 카드에 이 값이 있으면 이 값만 비교하므로, 어느 쪽에서 미루거나 나중으로 돌려도 다른 쪽에서 그대로 유지됩니다. 키가 있어서 기기가 숨겨진 글을 짐작해 맞춰 볼 수 없습니다. 이전 tend의 Fleet 호스트 카드에는 이 값이 없어 예전처럼 비교합니다. 업그레이드 전에 저장된 표시도 유지됩니다: 나중에 하기와 본 것 정리 표시는 보드에 보이는 리비전과도 맞춰 보고 오너의 다음 읽기에서 키 값으로 옮깁니다. 미루기 기준의 사건은 읽을 때마다 키 값으로 옮기고, 오너의 읽기가 옮기기 전까지는 기기의 읽기가 그 미루기를 깨우지 않습니다. 기기가 받는 `later_revision` 값은 업그레이드 때 한 번 바뀝니다.
- 오너의 미루기 표본은 미루기를 확인하는 그 오너 보드 읽기에서만 만듭니다. 기기용으로 남겨 둔 보드(2초 동안 다시 쓰므로, 오너가 더 큰 페이지에서 보고 미룬 질문이 없을 수 있음)나 외부 카드를 뺀 Fleet 읽기를 따로 보낸 결과(그 읽기만 시간이 넘으면 그 호스트가 기준에서 빠짐)는 쓰지 않습니다. 둘 다 다음 읽기에서 미루기를 깨웠습니다. 그래서 오너 보드를 만들 때 Fleet 호스트에 외부 카드만 읽는 요청(`external: "only"`)을 보내거나 기기의 외부 개수를 세는 일이 없습니다. 기기의 "좋아요"(Looks Good)도 개수를 세지 않습니다.
- 기기의 "본 것 정리"(`POST /api/home/dismiss-seen`)는 그 기기가 본 보드(외부 카드 없음)에서 미리 보고 정리합니다. 오너가 한 번에 정리한 묶음을 기기에서 되돌리면 기기 보드에 있는 카드만 되돌리고 그 이름만 돌려줍니다. 외부 카드의 정리 표시와 저장된 제목은 그대로 오너 쪽에 남고 기기 응답에는 나오지 않습니다. 기기 보드에 없는 카드를 기기가 정리하겠다고 보내면, 오너가 남긴 표시와 상관없이 없는 카드와 똑같이 답합니다.
- 기기가 외부 카드 id로 답변(`POST /api/decisions/requests/{id}`, 이 호스트든 Fleet 호스트든), 확인(`/api/decisions/seen`), 계속 두기(`/api/decisions/keep`), 모두 닫기(`/api/decisions/close-unanswerable`)를 보내면 없는 id를 보냈을 때와 상태 코드와 본문이 똑같은 응답을 받습니다. 외부 참여자의 일 진행 소식 알림(에이전트에게 보낸 것)도 같습니다. 그 카드가 있다는 것조차 알 수 없습니다. Fleet 호스트에서는 컨트롤러가 기기의 결정에 기기 표시(`device: true`)를 붙여 전달하고, 그 호스트의 데몬은 이 표시가 있을 때 같은 규칙을 적용합니다. 표면 이름(`surface`, `by_label`)으로는 기기인지 정하지 않습니다. 그래서 오너가 `by_label: "ios"`로 모두 닫기를 보내도 오너의 실제 결과를 받습니다(기기의 모두 닫기는 `by_label`과 상관없이 `ios`로 기록됩니다). 호스트가 없다고 답하는 오류도 기기에는 같은 404로 바꿔 보냅니다. `fleet_device_decisions_v2`이 막는 것은 정확히 이것입니다: 기기의 답변, 확인, 계속 두기, 모두 닫기, 이를 위한 읽기(`CollaborationGet`의 `peek`, 답장을 읽음으로 표시하지 않음), 그리고 위의 제출 확인. 이것들은 릴레이가 `fleet_device_decisions_v2`을 알리는 호스트에만 보냅니다(그 데몬이 `device_decisions_v2`을 알릴 때만 릴레이가 알립니다). 컨트롤러가 가진 호스트 정보가 오래되었어도 Fleet 관리자가 보낼 때 지금 연결된 릴레이가 알리는지 다시 확인하고, 알리지 않으면 보내지 않습니다(키 없는 이전 방식의 답변도 기기 표시를 달고 가므로 같습니다). 이 거절은 기기에 없는 id와 같은 응답으로 바꿔 보냅니다(제출 확인은 "알 수 없음"). 오너의 답변과 제출 확인은 예전처럼 읽으므로(기기용 읽기가 아님) 이 거절을 받지 않습니다. 이런 호스트에서는 기기가 이 동작들을 할 수 없고, 어떤 id든 없는 id와 같은 응답을 받습니다. 같은 호스트의 평범한 카드라도 그 호스트가 오래된 항목 정리나 리뷰 처리 기능을 알리면 기기에서 그 경로로는 닫거나 처리할 수 있습니다. 웹이나 Mac에서는 그대로 결정합니다.
- 협업 기록(`GET /api/collaboration`)은 운영자(대시보드 토큰이나 운영자 로그인)에게만 외부 참여자가 낀 기록(외부 참여자에게 보낸 일, 외부 참여자의 메시지, 내보내기 승인 카드)을 보여 줍니다. `public_read`의 익명 방문자, 뷰어, 기기 토큰에는 그 줄을 세지도 넣지도 않으므로 참여자·참여 id와 개수가 드러나지 않습니다. 인증을 끈 모드(auth off)도 운영자가 아닌 것으로 봅니다. 대시보드가 외부 참여자의 일 진행 소식을 그 일을 맡긴 에이전트에게 알리는 알림도 외부 기록으로 보고 뺍니다. 이 알림은 본문이 늘 `[tend:<일 id>] @<이름> (external participant) posted …`로 시작하므로, 업그레이드 전에 대시보드 콘솔에서 보낸 것으로 저장된 알림도 이 본문으로 알아보고 뺍니다. 평범한 기록이 외부 기록에 이어져 있으면(외부 참여자에게 보낸 일 아래에서 사람에게 묻는 질문 등) 그 기록의 `parent_request_id`와 `thread_id`를 빼서 보내고, 외부 기록의 id나 스레드로 `parent`·`thread` 필터를 걸면 없는 id와 같은 빈 결과를 줍니다. 그 밖의 필드(거둔 답장 깨우기 `withdrew_reply_wakes`, 시스템 질문이 함께 맡은 요청 `system_ask.covers`, `superseded_by` 등)에 들어 있는 외부 기록의 id도 모두 빼고, `q` 검색도 다른 기록을 가리키는 필드(`thread_id`, `parent_request_id`)로는 맞추지 않습니다. 운영자가 아닌 쪽의 검색에서 외부 모양의 낱말이 들어 있을 수 있는 필드(`xreq_`, `xdispatch-`, `_x`, `-x`를 대소문자 없이 포함)는 `[external]`로만 맞추고, 검색어를 포함해 질의의 어떤 값이든 그런 낱말이 들어 있을 수 있으면(스레드, 부모, 요청, work, workspace, 세션, 소켓, 룸, 창, 나중에 생기는 필터까지) 아무것도 찾지 않습니다(저장소와 메모리 메일함 모두). 그래서 응답이 가린 내용을 검색 결과나 개수로 확인할 수 없습니다. 이 넓은 기준에 걸리지만 응답에서는 가려지지 않는 필드는 자기 글자로 찾기만 어려워집니다. 보낸 세션이 사라져 tend가 대신 여는 답장 알림 항목도 외부 참여자에게 보낸 일의 답장을 다루면 외부 기록으로 봅니다(이 변경 전에 만든 항목은 불러올 때 표시합니다). 그래서 기기와 운영자가 아닌 사람은 그 항목을 보지도 처리하지도 못합니다. 이 항목은 보이는 범위로 나눠 엽니다: 외부 답장은 같은 세션의 평범한 항목에 합쳐지지 않고 따로 열리며, 평범한 항목이 외부 항목으로 바뀌지도 않습니다(정리할 때도 둘을 합치지 않습니다). 기기의 답변은 명시적인 승인·거절 결정까지 포함해 답을 쓰는 같은 잠금 안에서 그 줄이 외부 기록인지 다시 확인하므로, 확인과 쓰기 사이에 외부 항목이 되어도 기기는 없는 id와 같은 답을 받고 카드는 열린 채로 남습니다. 라우트가 이미 숨기는 카드에 대한 기기 답변도 저장소가 없는 id에 하듯 본문을 먼저 검사하므로, 빈 본문이나 너무 긴 본문에 대한 답이 같습니다. Fleet 호스트로 가는 기기 답변(`CollaborationReply`, 보고를 담은 `CollaborationReplyContract`, `DecisionAnswer`)은 모두 기기 표시를 달고 갑니다.
- 에이전트를 깨우는 tend의 외부 관련 프롬프트(외부 참여자의 질문, 진행 소식, 답장)는 tend 안에는 입력한 그대로 저장합니다(Codex 창 맞추기, 프롬프트 출처, 전달 확인에 씁니다). 운영자가 아닌 쪽에 나가는 응답에서는 에이전트의 `last_prompt`가 이런 프롬프트이면 그 필드를 아예 뺍니다. 대신 넣는 문구는 없습니다. 대상은 `public_read`·인증을 끈 모드에서 에이전트 기록을 담는 읽기(`/api/agents`, `/api/fleet`의 호스트 스냅샷, `/api/works`의 실행 창)와 `/api/events`, 기기의 `/api/device/fleet`, 기기용 Home의 에이전트 줄입니다. 지금 형식과 이전 형식, 업그레이드 뒤 프롬프트 기록에서 다시 읽어 온 프롬프트를 모두 알아보고, Fleet 호스트에서 온 에이전트 줄에도 같은 규칙을 적용합니다. 진행 소식 알림의 깨우기는 전달 방식(본문을 함께 넣는 방식, 메일함만 알리는 방식, 중단 뒤 다시 알리는 방식)과 상관없이 첫 줄에 외부 참여자의 일이라고 적고, 본문을 넣는 방식은 본문 표시로도 알아봅니다. 운영자가 아닌 쪽에 나가는 에이전트 기록(`/api/agents`, `/api/fleet`, `/api/works`, `/api/events`, 기기의 `/api/device/fleet`와 Home 에이전트 줄)에서는 외부 기록 id 모양(아래)을 담은 문자열 필드를 모두 뺍니다(예: 답장 깨우기를 따라 에이전트가 실행한 `tend msg wait <id>`가 남은 `pending_command`). 다른 Fleet 호스트의 에이전트 줄은 그 호스트가 스스로 분류해 보냅니다: 릴레이가 `fleet_agent_public_view_v1`을 알리면(그 데몬이 `agent_public_view_v1`을 알릴 때만) 스냅샷과 전환으로 보내는 에이전트 기록마다 그 기록 안에 `public_omit`(운영자가 아닌 쪽에 빼야 할 필드)을 넣어 보내고, 컨트롤러는 그 필드를 뺍니다. 목록은 그 호스트의 tendd가 기록을 쓰는 순간 바로 그 기록에서 계산하고, 기록과 따로 보관하지 않습니다. 그래서 늦게 전달된 전환이나 더 새 기록이 다른 기록의 목록을 쓰는 일이 없습니다. 자기 목록이 없는 기록과 이것을 알리지 않는 호스트의 에이전트는 자유 텍스트 없이(종류, 세션, 창, 상태, 시각 같은 구조 필드만) 보냅니다. 외부 기록 id는 `[tend:xreq_…]`, `request:xreq_…`, `result-xreq_…`, `XREQ_…`처럼 앞뒤에 무엇이 붙든 대소문자가 어떻든 글 어디서나 모양으로 찾습니다. 업그레이드 전에 외부 깨우기 프롬프트에서 만들어 저장된 제목·요약(본 것 정리의 되돌리기 제목, "좋아요" 리뷰 요약, 오래된 항목 일괄 정리(Bulk Older)의 미리 보기·확인 제목)이나 외부 기록 id를 담은 것은 기기에 일반 제목(에이전트 세션 id, "Reviewed in Home", "Result for review", "Question")으로 바꿔 보냅니다. 일괄 정리 제목은 항목을 가진 호스트가 바꾸고, 출처에서 외부 카드를 거르지 않는 Fleet 호스트의 제목은 기기에 모두 일반 제목으로 보냅니다. 기기의 결정 큐와 푸시에서 대기 에이전트 메시지가 외부 깨우기 프롬프트이거나 외부 기록 id를 담으면 "Open the agent to answer"로 바꾸고, 도구 이름이나 입력이 외부 기록 id를 담은 제공자 승인 카드(`tend msg wait <id>`)는 빼며, 기기가 그 카드 id로 결정해도 받지 않습니다. 빈 설명만 보여 주고 허용을 누르게 하면 무엇을 허용하는지 모르고 누르게 되기 때문입니다. 그런 요청은 에이전트 창에서 답합니다. 기기가 리뷰를 처리하면(`POST /api/decisions/reviews/{id}`) 이 호스트의 리뷰는 같은 규칙으로 요약을 바꿔 돌려주고, Fleet 호스트의 리뷰는 돌려주지 않고 결과(receipt)만 보냅니다. 오너에게는 저장된 그대로입니다. 답장 여러 개를 한 번에 알리는 깨우기의 "N개 더 옵니다"는 평범한 답장만 셉니다. 외부 참여자의 답장은 그것을 담은 깨우기에서 외부 표시와 함께 알립니다. 운영자 응답은 그대로입니다. 오너가 읽는, 마지막 프롬프트에서 만든 글(결정 큐의 대기 에이전트 메시지, 데스크톱 알림, 웹훅 미리 보기, 본 것 정리 제목, Home 카드 제목과 검토의 "요청한 내용")은 외부 깨우기 프롬프트를 포함해 예전과 같습니다. 기기가 읽는 글은 그런 프롬프트에서 나오지 않습니다. 기기의 큐 메시지와 푸시 미리 보기는 "Open the agent to answer"로, 그런 프롬프트에서 저장된 본 것 정리 제목과 "좋아요" 요약은 일반 문구로 보이고, 기기의 Home 보드는 그런 프롬프트를 뺀 에이전트 기록으로 만듭니다. 기기의 "좋아요"도 그 보드에서 검토를 기록하므로, 저장하고 돌려받는 요약이 그런 프롬프트에서 나오지 않습니다. 남는 점: 업그레이드 전에 메일함만 알리는 방식으로 이미 전달된 진행 소식 깨우기는 알림 id와 "console"만 담고 있어 알아보지 못하고 그대로 나갈 수 있습니다(참여자 이름이나 일 id는 들어 있지 않고, 그 알림 줄은 위처럼 기록에서 빠집니다).
- 외부 일을 따로 다루려고 일부러 바꾼, 오너에게도 보이는 동작(그 밖의 오너 읽기는 예전과 같습니다): 보낸 세션이 사라져 tend가 여는 답장 알림 항목은 보이는 범위로 나뉘므로, 같은 세션·같은 룸의 외부 답장과 평범한 답장이 예전처럼 카드 하나를 함께 쓰지 않고 카드 두 개로 열립니다. 대시보드가 외부 참여자의 진행 소식을 알리는 알림은 `web/dashboard` 대신 `external/notices` 콘솔에서 보내므로 오너도 보낸 쪽 룸을 그렇게 봅니다. 외부 참여자에게 보낸 일의 답장 깨우기는 받는 쪽 이름 대신 "an external participant"라고 적습니다. 여러 외부 질문을 묶은 깨우기는 `[tend]`로 시작하고, 진행 소식 깨우기는 첫 줄에 "about an external participant's assignment"라고 적습니다. 모두 tend가 기록이나 글만 보고(룸, 표시) 외부 일임을 알아보아 기기와 다른 읽는 쪽에서 빼기 위한 것입니다.
- 페어링한 기기의 "본 것 정리"는 운영자의 표시를 지우지 않습니다. 기기 보드는 가려져 있어 바뀌지 않은 카드도 다른 리비전으로 보일 수 있으므로, 줄이 바뀐 표시를 정리하는 일은 운영자 자신의 정리에서만 합니다. 기기용 필터를 지원하지 않는 Fleet 호스트(`needs_update`)에 새 평범한 결정이 생겨도 운영자의 미뤄 둔 프로젝트는 깨어납니다. 그 호스트의 미루기 표본은 운영자 보드의 평범한 카드(기기 보드와 같은 기준으로, 저장소의 `external` 표시까지 보고 외부 카드는 뺍니다. 기기 보드처럼 가린 뒤 사건 해시만 담으므로 그 호스트가 나중에 업데이트되어도 그것만으로 깨어나지 않습니다)로 만들고, 기기에는 보내지 않습니다. 기기의 대기 메시지와 "본 것 정리" 제목은 첫 줄을 떼거나 자르기 전에 원래 글 전체로 판단합니다. 그래서 외부 표시가 첫 줄 아래에 있는 예전 전체 형식의 진행 소식 깨우기도 기기에는 일반 문구로 보이고, 운영자가 그런 프롬프트에서 저장한 제목도 마찬가지입니다(표시에 제목이 외부 글에서 나왔는지 적어 두고, 그 기록이 없는 예전 표시는 기기에 외부일 수 있는 것으로 보아 저장된 제목 대신 세션 id를 보여 줍니다). 오래된 항목 일괄 정리도 기기에는 질문 글 전체를 판단한 뒤 제목을 자릅니다. 결정이나 협업 기록의 자유 텍스트 필드(질문의 본문과 제목, `decision.needed`, `decision.recommendation`, 선택지, 답변, 진행 소식 등 응답에 담긴 모든 문자열)가 tend의 외부 깨우기 프롬프트이면(어떤 문구든, 외부 표시가 첫 줄 아래나 진행 소식이 잘리는 자리 뒤에 있는 예전 전체 형식도) 저장된 글 전체로 판단해 `[external]`로 바꿉니다. 한 도우미가 필드를 가리지 않고 모든 문자열에 적용하며, 운영자가 아닌 쪽에 나가는 모든 JSON 응답도 공통 가리기 단계에서 같은 규칙을 거칩니다(기기의 결정 쓰기 응답이 되돌려 주는 리뷰·답변 포함). 기기의 Home 보드는 줄을 만드는 모든 글을 첫 줄을 떼기 전에 전체로 판단합니다. 에이전트의 필드(`recap`, `last_response`, `last_notification` 등)가 외부 깨우기 프롬프트이면 그 필드를 빼서 그런 필드가 없는 에이전트처럼 보이고, 그 밖의 입력(창, 실행, 결정 큐, 저장·예약 작업)의 문자열은 `[external]`로 바꾸며, 깨우기 프롬프트에서 온 예약 항목 제목은 일반 문구로 바꿉니다. 공개 `/api/events` 프레임(처음 상태와 모든 상태 변화)도 JSON 응답과 같은 가리기를 거칩니다. `last_prompt`뿐 아니라 `last_response`, `recap` 같은 어떤 필드든 외부 깨우기 프롬프트이면 `[external]`로 바꾸고 외부 id를 가립니다. 기기의 리뷰 결정 응답은 요약뿐 아니라 리뷰의 모든 문자열(결정의 needed, 선택지, recommendation 등)을 같은 규칙과 외부 id 가리기로 보냅니다. 기기의 결정 큐와 기록(그래서 그것으로 만드는 Home과 푸시도), 기기가 받는 제출 확인의 답변 발췌, 공개 협업 기록에 씁니다. 진행 소식은 잘리기 전의 저장된 글 전체로 판단합니다. Fleet 릴레이는 기기의 쓰기(답변, 답장, Keep, Seen, Close all)도 읽기처럼 그 연결의 데몬이 `hello`에 `device_decisions_v2`을 알릴 때만 보내므로, 릴레이 아래에서 데몬이 예전 것으로 돌아가도 기기의 쓰기를 오너의 것으로 처리하지 않습니다. 운영자에게는 예전과 같습니다.
- 외부 기록 id의 모양: 외부 참여자가 낀 기록(외부 참여자가 보내거나 받는 기록, 밖으로 보내는 릴레이 기록, 떠난 보낸 쪽에게 온 외부 답장 깨우기 항목, 대시보드가 보내는 외부 진행 소식)은 이제 `req_…`·`dispatch-…` 대신 `xreq_<나노초>_<n>_x`(보낸 일이면 `xdispatch-<uuid>-x`) 모양의 id를 받습니다. 오너가 받는 응답은 그 id 모양만 바뀌고 나머지는 그대로입니다.
- 승인된 외부 일 맡기기는 우편함에 쓰기 전에 보낼 줄을 먼저 `Sent`로 표시하고 받을 id(`xdispatch-<uuid>-x`)와 "dispatching" 표시를 적습니다. 보낼 줄과 우편함은 서로 다른 저장소라 한 트랜잭션으로 묶을 수 없기 때문입니다. 확실한 거절(약속이 닫히거나 끝남, 잘못된 요청)이면 `Refused`로 바꾸고, 우편함이 쓸 수 없거나 저장소 오류처럼 잠깐의 실패이면 줄을 "dispatching"으로 둡니다. 성공하면 첫 보내기의 입력 고정, 승인한 내용 기억, 표시 지우기와 실제 id 기록을 보낼 줄 저장소의 한 트랜잭션으로 함께 씁니다. 그래서 중간에 멈춰도 표시가 남아 다시 마무리할 수 있습니다. 두 쓰기 사이에서 프로세스가 멈추면 다음 승인 처리 때 "dispatching" 줄을 마무리합니다. 우편함에 이미 있으면(어느 id 모양이든) 확인합니다. 다만 약속 기한이 지나 우편함이 처음부터 취소된 채 저장한 줄(그 기록의 근거가 "dispatch committed after the engagement deadline")이면 중단 없이 보냈을 때처럼 `Refused`로 바꿉니다. 우편함이 그 id가 없다고 분명히 답할 때만, 약속이 아직 살아 있으면 같은 dispatch id로 한 번 보냅니다. 찾기나 보내기가 잠깐의 오류로 실패하면 줄을 그대로 두고 다음에 다시 시도합니다. 이렇게 아직 가는 중인 줄은 저장소에 `sent`와 표시로 남지만(어느 빌드도 두 번 보내지 않도록), 이 빌드는 보낸 것으로 읽지 않고 따로 `sending` 상태로 읽습니다. 우편함에 있든 없든 약속의 동시 진행 한도에서 한 자리를 차지하고(복구가 다시 보내기 전에 한도를 다시 확인해, 꽉 찼으면 중단 없이 보낼 때처럼 거절합니다), 첫 보내기 규칙에서는 앞선 보내기로 치지 않으며(확인된 보내기만 셉니다), 영수증·보낸 목록·감사 기록에는 "외부 참여자에게 보냄"이 아니라 `sending`("승인되어 릴레이가 보낼 차례, 아직 전달되지 않음")으로 나옵니다. 약속의 진행 중인 맡기기 수를 세다가 보낼 줄 저장소나 우편함 읽기가 실패하면 한도가 찬 것으로 보지 않고 오류로 다룹니다. 복구와 승인된 보내기는 줄을 그대로 두고 다음에 다시 시도하며(새 제안만 오류로 실패합니다), 승인된 일을 처리하다 난 로컬 저장소 오류도 거절이 아니라 다음 시도로 넘깁니다. 같은 dispatch id로 다시 보낸 제안은 한도를 보기 전에 기존 줄의 영수증(가는 중인 줄 포함)을 돌려주므로, 한도는 새 제안에만 적용됩니다. 알려진 한계: 이 줄이 남은 채 지금 배포된 빌드(origin/main)로 되돌리면, 그 빌드는 줄을 이미 보낸 것으로 읽으므로 두 번 보내지 않습니다. 대신 우편함에 쓰기 전에 멈춘 경우에는 그 맡기기가 보내지지 않은 채 `Sent`로 남습니다(중복 대신 누락). 또 배포된 빌드는 이 빌드가 `xdispatch-<uuid>-x`로 만든 승인 카드를 알아보지 못해 `dispatch-<uuid>`로 승인 카드를 하나 더 만들 수 있습니다(카드 중복이며 보내기 중복은 아닙니다).
- 소유자가 승인한 `@name` 일 맡기기는 제안마다 약속(engagement)을 한 번만 엽니다. 약속 id를 제안 id에서 만들고 열기 전에 먼저 찾으므로, 약속을 연 뒤 줄에 묶기 전에 멈춰도 다음 처리 때 같은 약속을 다시 씁니다. 약속을 열거나 묶거나 줄을 다시 읽다가 저장소 오류가 나면 승인된 줄은 다음 처리까지 대기로 남고 거절되지 않습니다. 거절은 참여자가 더 이상 유효하지 않거나 줄이 더 이상 묶기를 기다리지 않을 때뿐입니다. 외부 깨우기 문구에서 떼어 낸 글(첫 줄, 잘라 낸 사본, 응답 끝에서 뗀 질문)은 원문 전체의 분류를 함께 가집니다. Home의 "좋아요"는 리뷰에 그 표시(`summary_external`)를 저장하므로, 기기의 기록과 재요청 응답은 깨우기 머리줄 대신 "Reviewed in Home"으로 읽고 표시 자체는 기기에 가지 않습니다. 기기의 Fleet 보기는 16 KiB로 자르기 전에 모든 필드를 분류하고, 깨우기 응답에서 뗀 대기 질문은 기기의 Fleet 보기와 Home 보드에서 빠지며 대기 메시지에서는 일반 문구로 읽힙니다. 소유자 보드는 그런 단위에 `external_text`를 표시합니다.
- tendd는 저장하는 모든 리뷰 요약을 클라이언트가 무엇을 보내든 직접 분류합니다(`review_record`, `review_create`와 IPC·HTTP의 다른 모든 기록 경로). 요약 자체가 외부 깨우기 문구이거나 에이전트 줄이 가진 깨우기 문구(프롬프트, 응답, 요약, 제목, 알림)에서 떼어 낸 것(첫 줄, 문장, 앞부분을 자른 것, 그 첫 줄을 넣어 만든 줄)이면 `summary_external`로 저장합니다. 그래서 Tend for Mac이 첫 줄 요약으로 기록한 "좋아요"나 "되돌려 보내기"도 기기에서는 "Reviewed in Home"으로 읽힙니다. Tend for Mac은 바꾸지 않았습니다. 멈추기 전에 우편함에 이미 들어간 소유자 답을 다시 보내면, 참여자가 요청을 끝냈거나 약속이 닫힌 뒤라도 같은 답으로 봅니다. 영구 답 키를 끝남·유효성 검사보다 먼저 보므로 relay는 그 답을 보낸 것으로 기록하고 참여자의 일 보기에도 그 답이 나옵니다. 거절하지 않습니다. 푸시 배지는 기기 Home 보드와 같은 함수(`device_board_with`)로 만들므로, 기기 Home에서 빠진 차례 항목(외부 깨우기 응답에서 뗀 질문 등)을 배지가 세는 일이 없습니다.
- 리뷰 요약은 tendd의 Fleet 저장소가 가진 원격 호스트 에이전트 줄과도 비교해 분류합니다. 그래서 Tend for Mac이 원격 에이전트의 외부 깨우기에서 만든 카드에 "좋아요"를 해도 외부로 저장됩니다. 결정 기록("좋아요", "되돌려 보내기", 어느 클라이언트에서든)의 요약을 tendd가 보이는 어떤 에이전트 글에서도 찾지 못하면 `summary_external: "unknown"`으로 저장하고, 기기는 이것도 "Reviewed in Home"으로 읽습니다. 소유자는 모든 요약을 저장된 그대로 봅니다. `summary_external` 값은 `"external"` 또는 `"unknown"`이고 평범한 요약에는 없습니다. 승인된 답이 이미 relay에 기록됐거나, 멈추기 전에 같은 본문으로 우편함에 들어갔으면(영구 답 키) 약속의 유효성을 보기 전에 보낸 것으로 기록합니다. 그래서 재시작 전에 약속이 닫히거나 끝나도 거절로 바뀌지 않습니다. 우편함에 들어간 적 없는 답은 전처럼 닫히거나 끝난 약속이면 거절합니다.
- 기기는 tendd가 저장할 때 `"ordinary"`로 분류한 리뷰 요약만 저장된 그대로 읽습니다. 깨우기를 담지 않은 에이전트 자신의 결과 요약이거나, 결정 기록의 요약이 에이전트 글 전체 또는 Home이 그 글에서 만드는 첫 줄과 정확히 같을 때만 그렇습니다. 부분 문자열, 글의 일부, 짧은 무관한 글은 근거가 되지 않으므로 그런 요약은 `"unknown"`이 되어 일반 문구로 읽힙니다. 이전 빌드가 저장한 요약(`summary_external` 없음)도 멱등 재시도가 돌려주는 경우를 포함해 기기와 공개 읽기에서는 "Reviewed in Home" 또는 "Result for review"로 읽힙니다. 그래서 업그레이드 전의 기기 기록과 열린 결과는 그곳에서 요약을 잃습니다(받아들인 과잉 가림). 소유자는 모든 요약을 그대로 봅니다. 업그레이드 뒤에는, 배포된 빌드가 줄을 보냄으로 표시하기 전에 이미 우편함에 쓴(`dispatch-<uuid>`) 승인된 일 맡기기를 유효성·예산·끝남 검사보다 먼저 두 id 모양으로 찾아 보냄으로 마무리합니다. 그 사이 약속이 끝났어도 그렇습니다. 마감에 걸려 처음부터 취소된 채로 들어간 것만 거절합니다.
- 일 맡기기의 dispatch id(두 모양 모두)로 찾은 요청은 그 일 맡기기의 보내기와 같을 때만 보낸 것으로 봅니다. 다시 보낸 dispatch를 검사할 때와 같은 기준(보낸 이, 받는 이, 계약, 본문과 나머지 필드)입니다. 다른 요청이 그 id에 있으면 이유("the mailbox holds a different request under this assignment's dispatch id")를 남기고 거절하며 아무것도 보내지 않습니다. 승인 처리는 매번 먼저, 배포된 빌드가 보내다 멈춰 우편함에 이미 같은 dispatch가 있는 대기 중 일 맡기기를 모두 보냄으로 마무리한 뒤 예산을 셉니다. 그래서 새 승인이 그 옆에서 약속의 동시 진행 한도를 넘지 않습니다. 알려진 한계(소유자가 정할 열린 절충): 배포된 빌드가 승인된 `@name` 일 맡기기의 약속을 연 뒤 줄에 묶기 전에 멈췄다면, 업그레이드한 데몬은 그 제안에 약속을 하나 더 엽니다. 배포된 빌드는 약속과 제안을 잇는 정보를 저장하지 않았고(무작위 id, 생성 시각·참조 없음), 참여자와 Work로 맞추면 상관없는 약속을 합칠 수 있어 tendd는 추측하지 않습니다. 결과는 같은 참여자·Work에 약속이 하나 더 생기는 것이며, 새는 것도 두 번 보내는 것도 없습니다.
- 일 맡기기의 dispatch id는 모든 요청을 읽을 수 있는 릴레이 콘솔로 찾습니다. 그래서 제안한 창이 당사자가 아닌 요청이 그 id에 있으면, 찾기 실패로 줄을 영영 대기에 두지 않고 이유를 남겨 거절합니다. 찾기 오류는 나눠서 다룹니다. 없음은 없다는 뜻이고, 분명한 답(당사자 아님 등)은 이 보내기가 아닌 요청이 있다는 뜻이라 거절하며, 우편함이나 저장소를 쓸 수 없거나 실패할 때만 줄을 대기에 둡니다. 약속의 동시 진행 한도는 요청이 아직 열려 있는 보낸 일 맡기기를 오래된 것까지 모두 셉니다(약속은 30일 후속 확인 기간보다 길 수 있습니다). 우편함에 같은 dispatch가 열린 채 이미 있는데 아직 대기 중인 승인된 줄도 셉니다. 그래서 마무리 처리가 실패해도 새 보내기가 한도를 넘지 않고, 이 수를 읽지 못하면 새 보내기는 대기에 둡니다. 홈의 외부 묶음과 진행 중인 일의 후속 알림도 기간과 상관없이 봅니다. 소유자를 기다리는 것, 받은 메시지, 요청이 열린 보낸 일 맡기기는 오래되어도 보이거나 알리고, 닫힌 일 맡기기의 결과만 30일 안의 것을 보입니다.
- 약속의 동시 진행 한도는 우편함에서 셉니다. 일 맡기기가 열려 있는지는 우편함이 정하기 때문입니다. 두 dispatch id 모양 중 하나로 그 약속에 묶인 열린 작업 요청을 모두 세고, 가는 중인데 우편함에 아직 어느 모양으로도 없는 일 맡기기 줄(id만 읽습니다)을 더하며, 우편함 잠금 아래 한 번에 읽습니다. 그래서 보낼 줄의 상태는 한도에 상관이 없습니다. 배포된 빌드가 dispatch를 커밋한 뒤 `sent` 쓰기에 실패해 거절로 표시한 줄, 내용을 더 이상 읽을 수 없는 줄, 기간보다 오래된 줄도 요청이 열려 있는 동안 자리를 차지합니다. 읽기가 하나라도 실패하면(줄 id를 읽을 수 없을 때 포함) 그 약속으로는 새로 아무것도 보내지 않습니다. 승인된 일은 대기에 두고 새 제안은 오류로 실패합니다. 승인 처리는 매번 우편함에 같은 dispatch가 있는 거절된 일 맡기기도 보냄으로 마무리해, 소유자 화면에 보낸 것으로 보이게 합니다. 보낸 이의 자리가 후임 세션으로 넘어간 dispatch(답장 깨우기가 받을 답장의 보낸 이를 다시 묶음)는 처음 보낸 세션, 곧 처음 떠나온 세션과 비교합니다. 그래서 복구가 전달된 일 맡기기를 새 보낸 이 때문에 거절하지 않고 보냄으로 기록합니다.
- 배포된 빌드가 소유자 답을 우편함에 커밋한 뒤 전달 기록을 쓰다 실패해 거절로 표시한 줄은, 승인 처리 때마다 우편함의 영구 답 키(같은 본문)로 되살립니다. 전달 기록을 쓰고 줄을 보냄으로 바꾸므로 참여자가 답을 봅니다. 전달 기록에는 우편함의 답 식별자(`request_id`, `answers_seq`)를 함께 적습니다. 스키마를 초기화하지 않고 기존 표에 열만 더하므로, 배포된 빌드도 이름 붙은 열로 계속 읽고 쓰며 그 빌드가 쓴 줄은 남습니다(열 때 각 기록이 자기 줄의 `answers_seq`를 받습니다). 식별자마다 기록은 하나입니다. 같은 답을 두 번 제안해도(답 제안에는 중복 방지 키가 없습니다) 한 번만 전하고 한 번만 보이며, 우편함의 해당 업데이트가 기록에서 밀려난 뒤에도 같습니다. 예전에 두 번 적힌 기록도 줄의 내용으로 알아보고 저장소와 참여자 화면 모두에서 하나로 보입니다. 한 번의 승인 처리 안에서 어떤 약속의 예산 읽기, 마무리 처리, 저장소 접근이 대기로 남으면, 그 처리가 끝날 때까지 그 약속으로는 새로 아무것도 보내지 않습니다(줄 자체를 읽지 못하면 모든 약속). 그래서 한 줄의 잠깐 실패가 같은 약속의 다음 줄을 내보내게 하지 않습니다.
- 승인된 답은 그 질문의 전달 기록이 같은 본문(우편함처럼 앞뒤 공백을 지우고 비교)일 때만 이미 전달된 것으로 봅니다. 이미 답이 간 질문에 다른 답을 보내면 이유("a different answer to this question was already sent")를 남기고 거절하며, 승인 처리든 이후 승인 처리의 마무리든 보냄으로 표시하지 않습니다. 복구와 승인 처리의 실패할 수 있는 모든 단계(승인 카드 만들기와 연결, 카드 읽기, 거절·사양·닫힌 카드·직접 보내기 기록, 줄 읽기)는 오류를 버리지 않고 한 도우미를 거쳐, 그 줄을 다음 처리로 넘기고 그 처리가 끝날 때까지 약속의 새 보내기를 막습니다. 보내는 중에 약속에 묶인 `@name` 줄(새로 연 약속이든, 중단된 처리가 연 약속이든)은 보내기 바로 전에 막힌 약속인지 다시 확인합니다.
- 승인 처리가 보낼 줄을 읽을 때 내용을 읽을 수 없는 줄은 조용히 빼지 않고 알립니다(그 줄의 id와 약속은 각자의 열에서 읽습니다). 그 약속으로는 그 처리 동안 새로 아무것도 보내지 않습니다(약속에 묶이지 않은 줄이면 모든 약속). 저장된 필드를 읽을 수 없으면(제안자 기록, 줄 id) 승인된 일을 대기에 두고 약속을 막습니다. 분명한 의미상의 답만 거절합니다. 배포된 빌드가 `sent`를 쓴 뒤 승인 기록을 남기기 전에 멈춘 경우, 승인 처리 때마다 확인된 보내기의 승인 기록을 마무리합니다. 보낸 일 맡기기마다 내용 해시를 승인된 것으로 기억하고, 약속에 고정된 입력 묶음이 아직 없으면 가장 먼저 확인된 보내기의 입력을 고정합니다. 여러 번 해도 같고, 한 트랜잭션으로 씁니다. 복구가 우편함에 이미 있던 소유자 답의 전달 기록을 되살릴 때는 먼저 참여자 피드에 새 `updated` 이벤트를 붙입니다. 답을 읽을 수 없던 동안 원래 이벤트를 이미 소비한 참여자도 폴링으로 답을 찾습니다.
- 복구가 소유자 답의 전달 기록을 되살릴 때 기록을 먼저 쓰고 같은 기록에 "알림 빚"을 표시한 뒤 `updated` 이벤트를 붙입니다. 이벤트를 붙이면 표시를 지우고, 실패하거나 중간에 멈춰 남은 표시는 승인 처리 때마다 다시 붙입니다. 그래서 이벤트가 아직 읽을 수 없는 답을 가리키는 일도, 이벤트를 잃는 일도 없습니다. 본문이 빠진 전달 기록은 빈 답이 아니라 저장소 오류로 봅니다. 그 답은 충돌로 거절하지 않고 대기에 두며 약속을 막습니다. 약속의 고정 입력 묶음은 이제 "고정됨" 표시를 따로 남깁니다(빈 묶음도). 그래서 넓어지지 않습니다. 배포된 빌드가 고정하지 못한 묶음은, 어느 보내기가 먼저였는지 확실히 알 수 없으므로 확인된 모든 보내기가 함께 가진 입력(답은 입력이 없음)으로만 고칩니다. 읽을 수 없는 보낸 줄이 있는 약속은 그 처리에서 고치지 않습니다. 페어링한 기기가 IPC로 요청을 엿보거나 답할 때 돌려받는 요청에서 외부 id뿐 아니라 외부 깨우기 문장도 가립니다. 저장된 약속의 권한과 입력 수준은 엄격하게 읽습니다. 이 빌드가 읽을 수 없는 값(더 새 빌드가 쓴 값)은 거부로 보지 않습니다. 승인된 일은 대기에 두고 약속을 막으며, 소유자의 새 제안에는 503으로 답합니다.
- 리뷰 결정에 남는 메모(`chose: <선택지>` 다음 줄부터 사람이 쓴 말)는 페어링한 기기와 공개 읽기 경로에서 부분마다 따로 판별합니다. 선택지나 사람이 쓴 말에 외부 깨우기 문장이 있으면 기기의 기록과 제출 영수증에서 일반 문구로 보입니다. 이미 저장된 메모도 같습니다. 도구 입력이 JSON인 공급자 승인 카드(Claude와 Codex가 이렇게 보냄)는 키를 포함한 문자열마다 판별합니다. JSON 값 안에 깨우기 문장이 있으면 외부 id를 담은 카드처럼 기기에 가지 않고, 기기가 결정하면 409로 답합니다. 소유자 화면은 그대로입니다. 페어링한 기기가 홈과 내 차례를 읽을 때도 운영자 읽기처럼 평범한 미루기 복귀를 다시 저장합니다(외부 카드는 여전히 미루기를 깨우지도, 기준에 들어가지도 않습니다). 그래서 평범한 결정이 깨운 미룬 카드는 운영자가 홈을 다시 읽기 전에 그 결정에 답해도 돌아온 상태로 남습니다. 외부 참여자가 없으면 기기 읽기는 외부 카드가 생기기 전처럼 운영자 읽기와 같습니다.
- 공통 가리기: 운영자가 아닌 쪽(페어링한 기기와 원격 MCP 기기, 뷰어, `public_read` 방문자, 인증을 끈 모드)에 나가는 JSON 응답은 보내기 전에 한 곳에서 모든 문자열과 키를 훑어, `xreq_`나 `xdispatch-`가 나오면 낱말 어디에 있든(`result-xreq_…`, `foo_xdispatch-…`처럼 더 긴 낱말 안이라도) 대소문자와 상관없이 그 자리부터 낱말 끝까지를 `[external]`로 바꿉니다. 기기용으로 판단하는 제공자 승인 카드와 다른 글도 같은 방식으로 찾습니다. 줄 첫머리의 낱말이 id의 뒷부분으로 보이면(6자 이상, `_x`·`-x`로 끝나고 그 앞에 숫자가 있거나 소문자 16진수·`_`·`-`만 있는 것: 앞이 잘린 화면 끝부분이나 줄바꿈된 터미널 줄) 그것도 바꿉니다. 이 가리기는 글의 모양만 보고, 어떤 기록이 있는지는 묻지 않습니다. 그래서 호출한 쪽이 보낸 값이 그대로 되돌아오는 자리(JSON-RPC `id`, 요청한 프로토콜 버전, 오류 메시지 속 id)도 그런 기록이 있든 없든 똑같이 읽히고, 어떤 되돌림도 "이 id가 외부 기록인가"에 답하지 않습니다. 오류 메시지는 따로 고쳐 쓰지 않습니다. 대기 메시지는 줄이기 전에 원래 줄 전체로 판단합니다. 에이전트 기록과 이벤트 스트림의 필드 빼기, 기기의 대기 메시지와 제공자 승인 카드, 저장된 제목·요약도 같은 방식으로 글만 보고 판단합니다. 실제 외부 기록 id와 같은 모양으로 지어낸 id는 똑같이 처리됩니다. 운영자가 아닌 쪽이 받는 기록에서 외부 모양의 연결이나 필드 값은 진짜든 지어낸 것이든 그 자리에서 똑같이 `[external]`로 바뀝니다. 외부 모양이 든 필터는 그런 기록이 있든 없든 아무것도 찾지 않고(아래), 다른 필터는 평소대로 동작합니다. 평범한 기록은 외부 모양의 스레드를 시작할 수 없습니다. 외부 일에 대한 복구 항목과 대체 알림도 외부 id로 만들고(같은 세션의 평범한 중단은 따로 항목을 엽니다), 외부 id는 별도 번호를 써서 평범한 `req_` id 번호에 빈칸이 생기지 않습니다. 다시 시도한 외부 일 보내기는 두 id 모양 어느 쪽으로 저장된 기록이든 찾고, 남은 승인 카드 취소도 두 모양을 모두 시도합니다. 오너의 기록 커서는 `dispatch-`·`xdispatch-` 기록 뒤에서도 이어지고, Home의 인계 힌트도 네 모양(`req_`, `xreq_`, `dispatch-`, `xdispatch-`)을 모두 읽습니다. 필드별 규칙(카드·필드 빼기, 일반 제목)은 그대로 두고, 이것이 그 밑을 받칩니다. 그래서 평범한 질문의 `decision.needed`("Can I proceed with xreq_…?"), 답변, 요약, 대기 메시지처럼 자유 텍스트 안에 들어간 id도 나가지 않습니다. 남는 점: 이 변경 전에 만든 외부 기록은 `req_` id를 그대로 씁니다. 그 카드와 기록은 위처럼 기기와 다른 읽는 쪽에서 빠지지만, 그 밖의 곳에서는 그 id를 평범한 id처럼 다룹니다. 자유 텍스트(프롬프트, 답장, 에이전트 기록 필드)에 적혔든, 평범한 기록의 연결이나 필드(에스컬레이션의 `parent_request_id`, `run_id`)에 들어 있든, 필터로 쓰였든 바꾸거나 빼지 않고, 그 id로 필터하면 그것에 연결된 평범한 기록이 나옵니다. 설계상 남겨 둔 한계: 줄 첫머리의 `deadbeef-x` 같은 낱말은 아무것도 가리키지 않아도 가려지고, 세 줄에 걸쳐 줄바꿈된 id의 가운데 줄은 남으며, 운영자가 아닌 쪽의 JSON 읽기는 모두 자리 8개 중 하나를 쓰므로 부하가 몰리면 가릴 것이 없는 응답도 503이 될 수 있습니다. 요청 본문은 크기가 정해졌든 나뉘어(chunked) 오든 라우트의 본문 한도(64 KiB)까지 읽고, 그보다 크면 라우트처럼 413으로 거절합니다. 응답은 JSON만 16 MiB까지, 동시에 8개까지만 붙잡아 가리고(운영자가 아닌 쪽의 JSON 읽기는 모두 자리 하나를 씁니다), 빈 자리가 없으면 기다리게 하지 않고 바로 본문 없는 503을 돌려줍니다. 무언가를 바꿀 수 있는 요청(GET·HEAD·OPTIONS가 아닌 것)은 라우트가 자격을 확인하고 본문을 다 받은 뒤(10초 안), 핸들러를 돌리기 전에 따로 마련한 자리(동시에 64개)를 잡고, 자리가 없으면 아무것도 바꾸기 전에 503으로 돌려보냅니다. 그래서 쓰기가 끝난 뒤에 503이 나가는 일은 없습니다. 자격이 없는 요청은 자리를 잡지 않고, 원격 MCP 도구가 안에서 부르는 라우트는 도구의 자리를 그대로 씁니다. 이벤트 스트림은 건드리지 않습니다. 가리지 않는 것은 운영자 응답과, 권한이 확인된 `ext_*` 도구 결과(외부 참여자나 그에 연결된 기기가 부른 것)뿐입니다. 외부 참여자 토큰이라도 다른 경로의 응답은 가립니다. 이벤트 스트림은 JSON 응답이 아니어서 프레임마다 따로 거릅니다. 기기가 Fleet 호스트에서 읽는 큐·기록·일괄 정리 제목·화면 캡처·제출 확인(리뷰 처리 메모, 질문 답)은 그 호스트에서 가립니다. 릴레이는 그런 읽기를 연결마다 `hello`에 `device_redaction_v3`이 있는 데몬 연결로만, 기기용 표시를 단 요청 하나로 묻습니다. 데몬이 자기 저장소로 이미 가린 결과를 돌려주므로 외부 기록 id는 데몬 밖으로 나가지 않습니다(릴레이 아래에서 데몬이 바뀌어도 그 기능이 없는 데몬에는 묻지 않습니다). 기기의 질문 제출 확인에서 외부 기록은 원래 데몬이 없는 id와 똑같이 거절하고, 대시보드는 둘 다 `gone`으로 읽습니다. 기기용 화면 캡처는 그 데몬이 정확한 페인을 직접 캡처해 가린 글자만 보내고, 원본 바이트(`capture_raw_base64`)는 보내지 않습니다. 호출한 쪽이 보낸 글을 가려서 돌려주는 IPC 요청은 없습니다. 기능 이름은 `device_redaction_v3`·`fleet_device_redaction_v3`과 `device_decisions_v2`·`fleet_device_decisions_v2`입니다. 공개하지 않은 이 변경의 중간 빌드들이 동작이 다 갖춰지기 전에 `device_redaction_v1`·`_v2`와 `device_decisions_v1`(그리고 각각의 `fleet_` 이름)을 알렸으므로, 그 이름만 알리는 데몬이나 릴레이는 기기의 읽기와 쓰기 모두에서 이 기능이 없는 것으로 봅니다. 푸시도 보내기 전에 가립니다. Fleet 호스트의 릴레이가 `fleet_device_redaction_v3`을 알릴 때만(그 데몬이 `device_redaction_v3`을 알릴 때만) 기기용으로 읽습니다. Fleet 관리자는 지금 연결된 릴레이가 이것을 알리지 않으면 기기용 읽기(큐, 기록, 일괄 정리, 리뷰 제출 확인)를 보내는 시점에 거절하고, 그런 호스트는 기기에 `needs_update`만 보입니다. 보존 기간이 지나 메일함에서 지운 외부 기록의 id도 따로 영구 보관하므로(`collaboration_external_tombstones`) 기기가 그 id를 정확히 읽어도 없는 id와 같습니다.
- 남는 점: `operate` 기기는 화면 캡처(`POST /api/device/capture`)로 에이전트 창에 보이는 것을 그대로 볼 수 있습니다. 에이전트가 외부 참여자에게서 받은 일을 하고 있으면 그 내용도 화면에 보이는 만큼 보입니다. 대시보드의 `GET /api/terminal-sessions/{id}/capture`는 `public_read`와 인증을 끈 모드에서 누구나 읽을 수 있습니다(원래 그렇게 만든 기능). 캡처는 창을 그대로 보여 주는 기능이라 걸러 내지 않습니다. 다만 아래의 공통 가리기에 따라 운영자가 아닌 쪽에서는 그 안의 외부 기록 id(`xreq_…`·`xdispatch-…`)만 `[external]`로 바뀝니다. 에이전트의 응답·요약(`last_response`, `recap`)에도 에이전트가 쓴 만큼 그 일이 나올 수 있습니다.
- iOS 앱은 1개 이상이면 내 차례에 "외부 항목 N개가 기다리고 있습니다. 웹이나 Mac에서 결정하세요."를 보여 줍니다(누를 수 없는 안내).

## 지키는 경계

- 기기 토큰으로는 `ext_*` 도구가 보이지 않고, `tex_` 토큰으로는 기기 도구가 보이지 않습니다.
- 다른 참여자의 참여나 하위 작업은 존재하지 않는 것과 똑같이 `404`로 답합니다.
- 다른 호스트의 Work에 열린 참여는 P1에서 거부합니다.
- 쓰기 호출은 모두 참여자가 정한 idempotency key를 받습니다. 같은 key로 같은 내용을 다시 보내면 처음 결과를 돌려주고, 내용이 다르면 거부합니다.
- `/mcp` 요청 본문은 64 KiB를 넘지 못합니다. 인라인 증거는 항목 8개, 항목당 4 KiB, 합계 8 KiB까지입니다.
- 호출 횟수 제한은 없습니다(기기와 같음). 감사 로그에는 id와 상태만 남기고 본문은 남기지 않습니다.

---

# External participants: durability & revocation contract

The external-participant store (`external.sqlite3`, owner-only) is the durable
authority for who may act as an external participant. This note records the
contract the dashboard relies on when the store cannot be written — the case a
security review raised and the owner decided.

## Durable-first, fail hard

Every authority *removal* — revoking a participant, revoking an engagement,
voiding a replayed refresh family — rests on one minimal durable write:

- **Participant / engagement revoke:** a revoked marker, `UPDATE … SET
  revoked_at = …`, committed in its own transaction. Deleting the now-dead
  credentials and mutation keys is *cleanup* that runs afterward.
- **Replay void:** a tombstone row in `voided_families`, committed in its own
  transaction **before** the credential delete, so a failed delete cannot roll
  it back. `load_credentials` skips any family the tombstone names.

Startup reloads these markers, so a committed revoke or tombstone keeps refusing
the credential across a restart even if the follow-up cleanup never ran.

## When the marker / tombstone write itself fails

If the store cannot write the marker or the tombstone **at all**, nothing can be
made durable this attempt. The contract is:

1. **In-memory denial stays.** The participant / engagement / family is refused
   in memory at once (fail closed): the leaked access and refresh tokens stop
   working immediately, before the owner retries.
2. **The caller is told.** `revoke` returns the store error; the admin route
   answers **503** (`revoke was not saved; retry …`) and the owner CLI exits
   non-zero. A replay refresh returns a store error (`temporarily_unavailable`)
   rather than rotating.
3. **The owner (or the next refresh) retries.**
   - Revoke: the owner retries. The in-memory revoke does **not** short-circuit
     the retry — it re-attempts the durable marker until it lands. The owner
     must name the participant by **id** (or an unambiguous name); the CLI
     refuses a name that matches more than one participant and lists their ids,
     so a retry can never silently hit a *different* participant that was
     approved under the same name in the meantime.
   - Replay void: the family is held **denied in memory** (not dropped), so
     every subsequent refresh for it is refused *and* re-attempts the tombstone
     write until it succeeds. The current refresh token can never rotate again
     while the void is pending.

### The accepted residual

A **restart after a failed marker/tombstone write, before a successful retry**,
reloads the unchanged on-disk grant. This is the accepted contract, not a bug:
the store was unwritable, so nothing *could* be made durable; the owner was told
(503) and asked to retry, and in-memory denial held for the daemon's whole
uptime. Recovering across a restart would require a second durable store, which
the design deliberately does not add.

## Cleanup retries (no results left behind)

Credential and mutation-key deletion after a committed marker is best-effort,
but it must not leave result data on disk for the rest of the daemon's uptime:

- The in-memory mutation rows are kept until their durable delete **succeeds**.
  Because the engagement is now marked revoked (no longer live), the periodic
  expiry sweep finds it and retries the delete.
- A repeat revoke on an already-marked grant re-runs the cleanup rather than
  skipping it as a no-op.

### Cleanup eligibility: durable revoke, never in-memory deny

The sweep and cleanup may delete an engagement's mutation (idempotency) records
**only** when that engagement is cleanup-eligible:

- it has **expired by time** (`expires_at`, which lives on disk), or
- its revoke marker is **durably committed** (tracked separately from the
  in-memory deny; an engagement loaded with `revoked_at` from disk, or one whose
  marker write just committed, qualifies).

An engagement revoked **only in memory** (its marker write failed) is denied in
memory but is *not* cleanup-eligible. This matters because the mutation records
are the durable replay protection: if the sweep deleted them off the in-memory
deny flag alone, a restart before a successful revoke retry would reload the
still-active-on-disk grant **without** its idempotency records, and a retry of
an already-completed mutation would get `Fresh` and run a second time. Gating
cleanup on durable revoke (or time expiry) keeps the records until the revoke is
actually persisted.
