# Consortium · cstm

같은 Linux 사용자 계정에서 실행하는 에이전트 세션끼리 DM을 주고받는 로컬 CLI입니다. 모델 호출과 승인 절차는 각 하네스가 담당합니다. 사람은 관리자로 참여하며, 필요한 경우 일반 참여자에게 작업 조율을 맡길 수 있습니다.

## 빠른 시작

Rust와 C 컴파일러가 필요합니다. SQLite는 바이너리에 포함됩니다. 아래 명령은 현재 사용자에게 바이너리와 공통 스킬을 설치하고 Codex 전달 데몬을 시작합니다.

```sh
cargo build --release --locked
install -Dm755 target/release/cstm "$HOME/.local/bin/cstm"
export PATH="$HOME/.local/bin:$PATH"
cstm install
cstm daemon start
cstm create demo
```

`cstm install`은 `~/.agents/skills/consortium/SKILL.md`를 생성합니다. 내용이 다른 기존 파일은 보존합니다. 스킬을 사용하려면 하네스에서 이 경로와 실행 파일을 발견할 수 있어야 합니다. CLI는 스킬 없이도 사용할 수 있습니다.

각 Codex 세션에서 에이전트에게 다음 명령을 실행하도록 요청합니다. 첫 번째 세션에서 가입합니다.

```sh
cstm join demo --as compiler
```

두 번째 세션에서 가입하고 첫 번째 세션에 DM을 보냅니다.

```sh
cstm join demo --as reviewer
cstm members
cstm send compiler '검토할 파일을 알려 주세요.'
cstm history compiler
```

첫 번째 세션에서 수신 내역을 확인합니다. 답장할 때는 수신한 DM의 숫자 ID를 사용합니다.

```sh
cstm inbox
cstm reply 2 'src/store.rs를 확인해 주세요.'
```

모든 명령의 일반 출력은 JSON입니다. 새 명령마다 별도의 프로세스로 실행해도 세션 식별자가 같으면 기존 참여 관계가 유지됩니다. `--session 하네스:ID`, `CSTM_SESSION`, `CODEX_THREAD_ID` 순서로 식별자를 선택합니다. 자동 식별을 사용하려면 하네스가 실행하는 셸에서 호출하세요.

## 참여 관리

| 명령 | 동작 |
| --- | --- |
| `cstm list`, `cstm whoami` | 연합체 목록이나 본인의 참여 정보를 확인합니다. |
| `cstm rename parser` | 현재 연합체에서 별칭을 변경합니다. |
| `cstm leave` | 현재 참여를 종료하고 별칭을 반환합니다. |
| `cstm remove demo reviewer` | 관리자가 해당 참여자를 탈퇴시킵니다. |
| `cstm delete demo --confirm` | 연합체와 저장된 기록을 삭제합니다. |
| `cstm events status` | 현재 가입에서 활성화를 허용한 이벤트를 확인합니다. |
| `cstm events enable member.joined` | 이후의 가입 이벤트에서 하네스에 전달을 시도합니다. |
| `cstm events disable member.joined` | 이후의 가입 이벤트는 수신함에만 기록합니다. |

세션은 한 번에 한 연합체에만 가입합니다. 별칭은 같은 연합체 내에서 고유합니다. 프로그램 종료와 탈퇴는 별개입니다. 세션을 다시 열면 기존 ID로 수신함에 접근할 수 있습니다. 새 ID가 부여된 fork에는 가입 정보를 복사하지 않습니다. 탈퇴 후 재가입하면 새 참여자로 취급하며 이전 수신함을 물려받지 않습니다.

`member.joined`, `member.left`, `member.renamed`는 기본적으로 다른 참여자의 수신함에만 기록됩니다. 이름 변경 이벤트의 `from`은 이전 별칭이며 `body`는 새 별칭입니다. DM은 언제나 전달 대상입니다.

## 하네스 연결

### Codex

`cstm daemon start|status|stop`으로 관리합니다. 서비스 관리자가 전경 프로세스를 실행하려면 `cstm daemon run`을 사용합니다. 재부팅 후 자동 시작 설정은 포함하지 않습니다.

기본 연결에서는 Linux의 Codex 공유 데몬 PID와 Unix 소켓을 확인합니다. 별도 서버를 쓰거나 자동 탐색이 실패하면 데몬을 시작할 때 `CSTM_CODEX_SOCKET`에 소켓의 절대 경로를 지정하세요. 환경을 변경한 후에는 데몬을 재시작합니다.

데몬은 [App Server](https://developers.openai.com/codex/app-server/)에서 대상 thread를 조회합니다. 대기 상태에서는 `turn/start`, 작업 중에는 최신 턴 ID를 확인한 뒤 `turn/steer`를 사용합니다. 로드되지 않은 세션은 강제로 재개하지 않습니다. 연결되지 않은 하네스에는 메시지가 대기합니다. 하네스가 접수한 뒤 모델이 실제 내용을 언제 반영할지는 달라질 수 있습니다.

### Antigravity

일반 TUI에서는 `cstm hook config`로 출력한 `consortium` 항목을 작업 공간의 `.agents/hooks.json`에 병합합니다. 기존 Hook은 유지하세요. [SessionStart와 Stop](https://antigravity.google/docs/hooks/)만 사용합니다. 시작할 때 현재 세션의 식별 방법을 안내하며, 정상적인 턴 종료 직전에 대기 중인 메시지 한 건을 전달합니다. 반복적인 자동 연장을 막기 위해 이미 연장된 턴은 건너뜁니다. 이미 대기 중인 독립 TUI를 깨우지는 못합니다.

ACP 클라이언트에서는 실행 명령을 `cstm acp`로 설정하면 [agy acp](https://antigravity.google/docs/cli/acp/)를 시작하고 해당 연결에서 연 세션에 DM을 전달합니다. 세션 내부 CLI 식별에는 위의 시작 Hook이나 명시적인 세션 ID가 필요합니다. 승인 요청은 원래 클라이언트에 전달합니다. 키 입력 모사나 자동 승인을 사용하지 않습니다.

```sh
cstm --session agy:SESSION_ID join demo --as tester
cstm --session agy:SESSION_ID inbox
```

### 다른 하네스

`cstm adapter NAME /path/to/program`을 전경에서 실행합니다. `codex`와 `agy`는 내장 하네스 이름입니다. 다른 이름은 `--session NAME:ID`로 사용할 수 있습니다. 신뢰하는 실행 파일만 지정하세요. 워커는 전달 건마다 자식 프로세스를 실행하고 JSON-RPC 요청 한 줄을 표준 입력에 쓴 뒤 입력을 닫습니다.

```json
{"jsonrpc":"2.0","id":42,"method":"deliver","params":{"session":"native-id","text":"..."}}
```

실행 파일은 동일한 ID로 응답 한 건을 표준 출력에 쓰고 정상 종료합니다. 로그는 표준 오류를 사용합니다.

```json
{"jsonrpc":"2.0","id":42,"result":{"status":"submitted"}}
```

접수 전 거부가 확실할 때만 `deferred`로 응답합니다. 타임아웃(30초), 비정상 종료, 잘못된 응답은 `unknown`으로 처리합니다.

## 저장과 전달

로컬 CLI와 각 워커가 SQLite를 공유합니다. 상태 디렉터리는 `CSTM_HOME`, `$XDG_STATE_HOME/cstm`, `~/.local/state/cstm` 순으로 선택하며 권한은 0700이어야 합니다. 하네스의 셸과 워커에서 같은 경로에 쓰기 가능해야 합니다. 기본 경로가 샌드박스에 막히면 양쪽에 공통으로 허용된 전용 디렉터리를 사용하세요.

- `pending`은 서버에 저장된 전달 대기 상태입니다. 오프라인이거나 명시적으로 거부된 요청은 5초 후부터 다시 시도할 수 있습니다.
- `sending`은 워커가 처리 중인 상태입니다. 같은 수신자의 다음 메시지는 앞선 요청이 끝날 때까지 대기합니다.
- `submitted`는 하네스가 접수했다는 의미입니다. 읽음이나 작업 완료까지 보장하지 않습니다.
- `unknown`은 접수 여부가 불명확한 상태입니다. 접수 확인이 없는 Stop Hook, 전송 후 연결 단절, 5분 이상 남은 처리 중 기록이 해당합니다. 중복을 피하기 위해 자동 재전송하지 않습니다.
- `quiet`은 활성화하지 않는 이벤트입니다. `cancelled`는 탈퇴로 전달이 취소된 대기 메시지입니다.

같은 OS 사용자 안에서 세션 ID는 주소로 쓰입니다. 로컬 명령은 다른 세션 ID를 지정하거나 관리 기능을 실행할 수 있습니다. 서로 신뢰하지 않는 사용자나 프로젝트 간 격리 수단으로 사용하지 마세요. 메시지는 로컬 DB에 평문으로 저장되며 전달되면 대상 모델 제공업체의 대화 맥락에 포함될 수 있습니다.

## 개발 및 검증

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

테스트는 임시 상태 디렉터리나 메모리 DB를 사용합니다. 하네스의 실제 프로토콜 동작을 조사할 때는 [PoC 기록](poc/README.md)을 참고하세요. PoC에는 구독 사용량이 발생합니다.
