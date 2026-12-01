# CLI의 홈과 탐색

`tend home`으로 **홈**을 엽니다. `tend dashboard`, `Alt-3`,
`tend watch --screen board`로도 같은 작업 보드를 열 수 있습니다. 홈은 웹 대시보드와
동일한 `WorkSnapshot`에서 저장된 작업, 연결된 이슈, 실행과 에이전트를 읽습니다.

`tend explore`와 `tend watch`는 모두 **탐색**의 **모니터링** 화면을 엽니다.
[모니터링 레이아웃과 단축키](WATCH.ko.md)

## 열기

```bash
tend dashboard
tend dashboard --since 7d        # 요약의 ACT/WACT 기간
tend dashboard --sort active     # attention(기본), activity, active, name
tend dashboard --include-paneless
tend dashboard --theme mono
```

`prefix + D`는 popup에서 `tend dashboard`를 실행하며 `tend init`이 설치합니다.
다른 watch 화면은 키 하나로 갑니다(`Alt-1` topology, `Alt-2` 협업).

플래그는 그 실행에만 적용됩니다. `--since`는 `tend stats --since`와 같은 값을
받고(`today`, `24h`, `7d`, 로컬 날짜, RFC3339, `all`), 잘못된 값은 화면을 열기
전에 오류가 됩니다. board 안의 `:sort`는 순서를 바꾸고 저장합니다
(`[watch] board_sort`).

## 키

| 키 | 동작 |
| --- | --- |
| `j`/`k`, `g`/`G` | Work 이동 |
| `Tab` / `]`, `Shift-Tab` / `[` | Work 안 agent 커서(`▸`) 이동 |
| `Enter` / `o` | `▸` agent pane으로 이동 / 미리보기 |
| `p` / `P` | `▸` agent / Work의 모든 live agent에 프롬프트 |
| `R` / `A` | `▸` agent / 모든 live agent 중단(확인) |
| `K` | `▸` agent의 pane 닫기(확인) |
| `c` | `▸` agent의 마지막 프롬프트 복사 |
| `m` | `▸` agent에게 메시지(정확한 agent session) |
| `b` / `M` | 그 agent의 메일함. 안에서 `i` claim, `e` 답장, `x` 대기 중인 보낸 요청 철회 |
| `/` 후 입력 | Work 필터 (그냥 누르는 글자는 동작 키) |
| `?` | 도움말 |

## 이전 dashboard와 달라진 점

- **ACT/WACT는 pane 단위로 나눈 뒤 Work가 지금 가진 pane들을 합칩니다**(두 서버에
  같은 id가 보이면 `?`). 이전 콘솔은
  tmux session 이름으로 나눠서 한 session의 Work가 모두 같은 값을 보였습니다. 각
  행에 `ACT` 열이, detail에 ACT·WACT가, 모서리에 모든 세션 합계가 나오며
  `--sort active`로 그 순서로 정렬합니다. 작업 중인 agent 수 기준은 `:sort busy`로
  쓸 수 있습니다.
- **tend가 소유한 PTY session**은 Work가 아니어서 나오지 않습니다. `tend watch`가
  보여줍니다.
- 이전 카드 콘솔은 제거되었습니다.
