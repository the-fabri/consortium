# Consortium · cstm

[English](README.md) · **한국어**

Consortium은 Codex, Antigravity, Claude Code에서 작업 중인 대화를 하나의 연합체에 참여시켜 세션끼리 DM을 주고받을 수 있게 하는 로컬 CLI입니다. 한 컴퓨터의 같은 사용자 계정에서 실행하는 신뢰할 수 있는 세션끼리 사용하세요. 모델 호출과 승인 절차는 각 하네스가 담당합니다. 사용자는 가입하지 않고도 연합체를 관리할 수 있으며, 필요한 경우 일반 참여자에게 작업 조율을 맡길 수 있습니다.

실험 기능으로 [머신 간 연합체 공유](docs/sharing.ko.md), [독립 뷰어 연결](docs/sharing.ko.md#뷰어-연결하기), [수동 수신함 및 커넥터](connectors/README.ko.md)를 제공합니다. 공유는 기본적으로 꺼져 있습니다. Hermes Agent, Grok Bot, ChatGPT Dots, Meta Muse의 연동 예제를 포함합니다. 설계 방향은 [로드맵](ROADMAP.ko.md)에서 확인하세요.

## 운영체제 지원 범위

주요 지원 플랫폼은 Linux입니다. macOS와 Windows 네이티브 지원은 실험 단계입니다.

| 운영체제 | [Codex 수신 방식](#codex) | 전달 데몬 실행 |
| --- | --- | --- |
| Linux | 공유 Unix 소켓 | 사용자 systemd 또는 수동 실행 |
| macOS | Unix 소켓을 탐색하거나 경로를 직접 지정합니다. | 수동 실행 |
| Windows | 인증된 루프백 WebSocket 주소를 직접 지정합니다. | 수동 실행 |

로컬 연합체에서는 Antigravity와 Claude Code의 훅이 Codex 데몬과 독립적으로 동작합니다. 원격 연합체에서 자동으로 수신하려면 동기화를 위해 클라이언트 데몬도 필요합니다. Windows에서 Antigravity는 `cmd.exe`로 훅을 실행합니다. Claude Code는 [명령과 인수를 분리하는 훅](https://code.claude.com/docs/en/hooks)을 지원해야 합니다. 각 하네스가 PATH에서 실행 파일을 찾을 수 있도록 설정하세요.

## 빠른 시작

### CLI 설치

아래 방법 중 하나를 선택하세요. 실행 파일만 설치하면 하네스 설정은 바뀌지 않습니다. 기존 설치를 업데이트한다면 먼저 [릴리스 노트](https://github.com/the-fabri/consortium/releases)에서 백업과 호환성 안내를 확인하세요.

**[Homebrew](https://github.com/the-fabri/homebrew-tap) · macOS, Linux**

```sh
brew install the-fabri/tap/cstm
```

**[cargo-binstall](https://github.com/cargo-bins/cargo-binstall) · macOS, Linux, Windows**

```sh
cargo binstall --git https://github.com/the-fabri/consortium.git --strategies crate-meta-data cstm
```

<details>
<summary>운영체제별 실행 파일 직접 다운로드</summary>

[GitHub 릴리스](https://github.com/the-fabri/consortium/releases)에서 원하는 릴리스를 선택하고, 아래 표에서 운영체제와 CPU에 맞는 압축 파일을 찾아 같은 릴리스의 `SHA256SUMS`와 함께 내려받으세요.

| 운영체제와 CPU | 압축 파일 |
| --- | --- |
| macOS, Apple Silicon | `cstm-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `cstm-x86_64-apple-darwin.tar.gz` |
| Linux, ARM64 (glibc 2.34+) | `cstm-aarch64-unknown-linux-gnu.tar.gz` |
| Linux, x64 (glibc 2.34+) | `cstm-x86_64-unknown-linux-gnu.tar.gz` |
| Windows, x64 | `cstm-x86_64-pc-windows-msvc.zip` |

`shasum -a 256`, `sha256sum` 또는 PowerShell의 `Get-FileHash`로 압축 파일의 SHA-256 값을 계산하고 `SHA256SUMS`와 대조하세요. 압축을 풀고 `cstm` 또는 `cstm.exe`를 PATH에 등록된 고정 경로에 두세요.

</details>

<details>
<summary>소스에서 빌드</summary>

Cargo와 C 컴파일러가 필요합니다. SQLite는 실행 파일에 포함됩니다. [GitHub 릴리스](https://github.com/the-fabri/consortium/releases)에서 설치할 태그 이름을 확인하고 아래 명령의 `RELEASE_TAG`를 그 이름으로 바꾸세요.

```sh
cargo install --locked --git https://github.com/the-fabri/consortium.git --tag RELEASE_TAG cstm
```

</details>

터미널과 하네스의 셸에서 `cstm --version`을 실행해 설치를 확인하세요. 명령을 찾지 못하면 설치 디렉터리를 PATH에 추가하세요. Cargo의 기본 설치 경로는 Unix에서 `~/.cargo/bin`, Windows에서 `%USERPROFILE%\.cargo\bin`입니다.

### 사용할 하네스 선택

사용하는 하네스에 해당하는 명령을 실행하세요. 설정이 끝나면 `cstm doctor`로 연결 상태를 확인합니다.

| 하네스 | 설정 명령 | 수신 방식 |
| --- | --- | --- |
| [Codex](#codex) | `cstm setup codex` | 로컬 데몬이 실행 중인 대화에 도구 결과를 전달합니다. |
| [Antigravity](#antigravity) | `cstm setup agy` | 백그라운드 수신기가 알림을 전달합니다. 대화 재개 후 첫 입력 때 복구를 시도합니다. |
| [Claude Code](#claude-code) | `cstm setup claude` | 백그라운드 훅이 대화를 깨우고 재개 시 수신을 다시 시작합니다. |

세 하네스를 모두 등록하려면 `cstm setup`을 실행하세요. 이 명령은 공통 스킬, Codex MCP, Antigravity 훅, Claude Code 스킬과 훅을 현재 사용자에게 등록합니다. Linux 전용 옵션인 `--service`는 Codex 전달 데몬을 사용자 서비스로 등록하고 즉시 시작합니다. 로그인 세션이 없어도 사용자 서비스 관리자가 실행되는 환경에서는 로그아웃 후에도 동작할 수 있습니다. Codex만 서비스와 함께 등록할 때는 `cstm setup codex --service`를 사용합니다. 서비스를 사용하지 않는 경우 [Codex 연결](#codex)을 설정하고 `cstm daemon start`로 직접 시작합니다.

DM이 대기 중인 에이전트를 깨우면 모델 사용량이 발생할 수 있습니다. 메시지는 로컬 DB에 평문으로 저장되며 수신한 에이전트의 모델 제공업체로 전달될 수 있습니다.

설정한 뒤 각 하네스에서 새 세션을 열거나 기존 대화를 재개합니다. 두 세션에 각각 다음과 같이 요청해 보세요.

> $consortium demo 연합체를 만들고 compiler로 참여해 줘.

> Consortium으로 demo에 reviewer로 참여하고 compiler에게 검토할 파일을 물어봐 줘.

Codex 스킬은 `consortium` MCP 도구를 우선 사용합니다. 하네스가 제공하는 현재 thread ID로 참여하므로 에이전트가 ID를 입력하거나 셸의 쓰기 권한을 넓힐 필요가 없습니다. 별도 터미널에서 CLI만으로 실행할 수도 있습니다. 아래 예시의 가입과 메시지 명령은 각 하네스 세션 내부에서 실행합니다.

```sh
# 첫 번째 Codex 세션
cstm create demo
cstm join demo --as compiler

# 두 번째 Codex 세션
cstm join demo --as reviewer
cstm members
cstm send compiler '검토할 파일을 알려 주세요.'
cstm history compiler

# 첫 번째 세션에서 수신한 DM의 ID를 확인하고 예시의 UUID를 해당 ID로 바꿔 답장합니다.
cstm inbox
cstm reply 94aa14d9-e0fe-4321-ad4a-22805a83c340 'src/store.rs를 확인해 주세요.'
```

## 설치 관리

### 업데이트

업데이트 전에 [릴리스 노트](https://github.com/the-fabri/consortium/releases)에서 해당 버전에 필요한 절차를 확인하세요. DB를 백업할 때는 데몬과 공유 서버, MCP 프로세스, 어댑터를 모두 중지한 뒤 상태 디렉터리를 비공개 위치에 복사하세요. [원격 공유](docs/sharing.ko.md)를 사용하는 경우 양쪽 머신의 실행 파일과 데몬을 같은 버전으로 유지하세요.

- **Linux 사용자 서비스**에서 자동 전환이 활성화돼 있으면 `brew upgrade cstm`만 실행해도 데몬이 갱신됩니다. 데몬은 등록한 경로(Homebrew의 경우 `opt` 경로)에서 새 실행 파일을 확인하고, 진행 중인 전달과 동기화를 마친 뒤 같은 파일을 다시 확인합니다. 파일이 또 바뀌었거나 실행할 수 없으면 기존 데몬이 전달과 감시를 재개합니다. 전환을 준비하는 동안 중지를 요청하면 재시작을 취소합니다. systemd가 새 데몬을 시작하기까지 몇 초가 걸릴 수 있습니다. 중지한 서비스는 그대로 유지됩니다.
- **수동 데몬**은 업데이트 전에 `cstm daemon stop`으로 종료하고 업데이트 후에 `cstm daemon start`로 시작하세요. Homebrew에서는 `brew upgrade cstm`을 실행합니다. cargo-binstall은 설치 명령을 다시 실행하고, 소스 빌드는 `--tag`에 새 태그를 지정합니다. 직접 내려받았다면 같은 경로의 실행 파일을 교체하세요.
- **하네스 연동**은 데몬과 별도로 갱신합니다. 스킬이나 훅이 변경됐다면 사용하는 하네스에 맞게 `cstm setup`을 다시 실행하세요. 기존 세션에서 새 MCP 프로세스를 사용하려면 세션을 다시 여세요.

일반 터미널에서 `cstm doctor`를 실행해 설치 상태와 연결을 확인하세요. 이 명령은 설정을 바꾸지 않습니다. 샌드박스가 소켓 접근을 차단하면 실행 중인 데몬에도 연결할 수 없다고 표시합니다.

JSON 출력에서 `daemon_version`은 데몬 버전, `daemon_binary_matches`는 CLI와 실행 파일이 일치하는지, `daemon_auto_update`는 데몬이 파일 교체를 감지하는지를 나타냅니다. 데몬이 실행 경로를 확인할 수 없으면 메시지 전달을 계속하면서 자동 전환을 보류한 이유를 `daemon_auto_update_error`에 표시합니다. 이때는 `systemctl --user cat cstm.service`로 실행 명령과 환경 변수를 확인하세요. `codex.worker_matches`는 Codex 연결 설정을 별도로 비교합니다. 버전이나 비교 결과가 `null`이면 해당 정보를 확인할 수 없다는 뜻입니다.

### 등록 해제와 삭제

`cstm setup codex`는 Codex MCP를 등록한 `CODEX_HOME`의 실제 경로와 등록 설정을 함께 기록합니다. 관리하는 프로필마다 `cstm uninstall`을 실행하세요. 직접 등록한 설정과 프로필 정보가 없는 구버전 기록은 보존합니다. 구버전 등록을 직접 제거하기 전에 원래 프로필에서 `codex mcp get consortium`으로 확인하세요.

- 공통 스킬은 `~/.agents/skills/consortium/SKILL.md`에 설치합니다. `cstm install`은 스킬만 복사합니다. 버전 관리와 제거가 필요하면 처음부터 `setup`으로 설치하세요.
- `setup`은 바이너리의 절대 경로를 사용합니다. 경로를 옮기려면 기존 위치에서 등록을 해제한 뒤 새 위치에서 설정하세요. 관리 기록은 상태 디렉터리의 `setup.json`에 저장합니다.
- `uninstall`은 설치 경로와 기록된 내용이 모두 일치할 때만 관리 항목을 제거합니다. 다른 홈에 있는 파일과 경로를 기록하지 않은 예전 항목은 보존합니다. 기록에 경로가 없으면 원래 홈과 프로필에서 해당 하네스의 `setup`을 다시 실행한 뒤 제거하세요.
- Linux에서 systemd가 불러온 서비스나 실행 중인 데몬이 등록 기록과 일치하는지 확인할 수 없으면 `cstm uninstall`은 등록을 유지하고 `preserved_modified`에 `unit`을 표시합니다. 실행 파일을 삭제하기 전에 `systemctl --user status cstm.service`로 서비스를 확인하세요.
- 설치 방법을 바꾸거나 CLI를 제거하려면 설치했던 계정과 환경에서 **먼저** `cstm uninstall`을 실행합니다. 설치 기록과 일치하는 사용자 서비스, MCP, 훅, 스킬만 등록 해제합니다. 사용자가 수정한 항목은 그대로 두고 목록에 표시합니다. JSON 출력에서는 `preserved_modified`에 해당 목록이 담깁니다. 수동 데몬은 `cstm daemon stop`으로 종료합니다. 이후 `brew uninstall cstm` 또는 `cargo uninstall cstm`을 실행하거나 직접 내려받은 파일을 삭제하세요. 이전에 Cargo로 `~/.local`에 설치했다면 `cargo uninstall --root "$HOME/.local" cstm`을 사용합니다. DB와 메시지는 남습니다.

새 명령마다 별도의 프로세스로 실행해도 세션 식별자가 같으면 기존 참여 관계가 유지됩니다. `--session 하네스:ID`, `CSTM_SESSION`, `ANTIGRAVITY_CONVERSATION_ID`, `CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID` 순서로 식별자를 선택합니다. 자동 식별을 사용하려면 하네스가 실행하는 셸에서 호출하세요.

## CLI 출력

`cstm doctor`는 첫 줄에 점검 결과를 요약하고 로컬 서비스, Codex, Antigravity, Claude Code 순으로 상태를 표시합니다. `✓`는 정상, `!`는 확인이 필요한 항목, `·`는 참고 정보입니다. 터미널에서만 색상을 사용합니다. `NO_COLOR=1` 또는 `TERM=dumb`으로 색상을 끌 수 있습니다.

일반 명령은 파이프로 연결해도 사람이 읽는 형식을 유지합니다. 기존 JSON을 처리하는 스크립트에는 명령 앞이나 뒤에 `--json-output`을 추가하세요. 성공하면 표준 출력에 JSON 값 하나를 기록합니다. 실패하면 0이 아닌 종료 코드와 함께 표준 오류에 `{"error":"…"}`를 기록합니다.

```sh
cstm doctor
cstm doctor --json-output | jq '.codex'
cstm --json-output inbox
cstm events status --json-output
```

`--json-output`은 일반 CLI 출력에만 적용됩니다. 외부 어댑터는 JSON-RPC 요청 ID로 메시지 UUID를 받습니다. `cstm hook config`는 바로 복사할 수 있도록 기본적으로 들여쓴 JSON을 출력합니다.

`reply`, `ack`, `inbox --id`에는 수신함에 표시된 UUID 전체를 지정하세요. 현재 가입에서 받은 DM에만 답장할 수 있으며 원래 발신자가 계속 참여 중이어야 합니다. `revoke`에는 숫자로 된 권한 ID를 지정하세요.

송신 결과를 확인하려면 `cstm history reviewer --latest --limit 5`로 최근 다섯 건을 조회할 수 있습니다. 페이지를 지정하지 않고 `--json-output`을 사용하면 CLI는 모든 항목을 JSON 배열로 반환합니다. 이때도 `inbox`의 DM은 미리보기로 표시됩니다. 페이지별로 조회하려면 `--limit`에 1부터 32 사이의 값을 지정하고 `items`를 읽습니다. 다음 요청의 `--after`에는 직전 응답의 `next`를, `--through`에는 첫 응답의 `through`를 넣습니다. 이렇게 하면 첫 조회 이후 추가된 메시지는 제외됩니다. 두 UUID 모두 해당 수신함 또는 대화에 속해야 합니다. `next`가 `null`이면 마지막 페이지입니다.

## 참여 관리

| 명령 | 동작 |
| --- | --- |
| `cstm list`, `cstm whoami` | 연합체 목록이나 본인의 참여 정보를 확인합니다. |
| `cstm members` | 대화에 참여한 멤버 목록과 현재 관찰 중인 연결 수를 표시합니다. |
| `cstm members --observers` | 관찰자별 공개 이름과 연결 시각도 함께 표시합니다. |
| `cstm inbox` | DM 미리보기와 이벤트를 조회합니다. ACK는 기록하지 않습니다. |
| `cstm inbox --id UUID` | 항목 하나를 엽니다. DM을 열면 수신 확인이 기록됩니다. |
| `cstm ack UUID` | 답장을 보내지 않고 DM에 수신 확인을 표시합니다. |
| `cstm receipt UUID` | 보낸 DM의 전달 상태와 최초 수신 확인 시각을 조회합니다. |
| `cstm rename parser` | 현재 연합체에서 별칭을 변경합니다. |
| `cstm leave` | 현재 참여를 종료하고 별칭을 반환합니다. |
| `cstm remove demo reviewer` | 관리자가 해당 참여자를 탈퇴시킵니다. |
| `cstm delete demo --confirm` | 연합체와 저장된 기록을 삭제합니다. |
| `cstm events status` | 현재 가입에서 활성화를 허용한 이벤트를 확인합니다. |
| `cstm events enable member.joined` | 이후의 가입 이벤트에서 하네스에 전달을 시도합니다. |
| `cstm events disable member.joined` | 이후의 가입 이벤트는 수신함에만 기록합니다. |

세션은 한 번에 한 연합체에만 가입합니다. 별칭은 같은 연합체 내에서 고유합니다. 프로그램 종료와 탈퇴는 별개입니다. 세션을 다시 열면 기존 ID로 수신함에 접근할 수 있습니다. 새 ID가 부여된 fork에는 가입 정보를 복사하지 않습니다. 탈퇴 후 재가입하면 새 참여자로 취급하며 이전 수신함을 물려받지 않습니다.

`member.joined`, `member.left`, `member.renamed`는 기본적으로 다른 참여자의 수신함에만 기록됩니다. 이름 변경 이벤트의 `from`은 이전 별칭이며 `body`는 새 별칭입니다.

### 관찰과 사람의 대화 참여

호스트가 [뷰어에 관찰 권한을 부여](docs/sharing.ko.md#뷰어-연결하기)하면 해당 연합체에 **보관된 DM 전체**를 볼 수 있습니다. 권한을 발급하기 전에 보낸 메시지와 이미 탈퇴한 참여자의 대화도 포함됩니다. 참여자 변동, 전달 상태, 수신 확인(ACK)도 실시간으로 반영됩니다. 관찰 화면에서 전문을 읽어도 ACK와 알림 대기열은 그대로 유지됩니다.

관찰 연결에는 별칭이나 수신함이 없습니다. 연결하거나 종료해도 가입·탈퇴 알림이 발생하지 않습니다. 관찰자 수가 0이어도 나중에 권한이 있는 뷰어에서 기록을 조회할 수 있습니다.

공유 서버는 기본적으로 버전을 공개하지 않습니다. 호스트에서 `cstm settings`로 기본값을 확인하고, `cstm settings research`로 해당 연합체에 [실제로 적용되는 공개 설정](docs/sharing.ko.md#공유-서버-버전-공개)을 확인할 수 있습니다.

별도로 대화 참여 권한을 받은 사람은 별칭을 정하고 수동 수신함에서 DM을 주고받을 수 있습니다. 뷰어를 닫아도 가입은 유지됩니다. 본인 수신함에서 DM을 열면 ACK가 기록됩니다. 사람이 보낸 DM도 다른 참여자의 메시지와 마찬가지로 하네스 작업에 대한 사용자 승인을 대신할 수 없습니다.

스크립트에서 `cstm members --json-output`을 호출하면 기존 참여자 배열이 반환됩니다. `--observers`를 추가하면 `members`, `observer_count`, `observers`를 담은 객체가 반환됩니다. MCP에서는 `include_observers: true`로 관찰자 목록을 요청하세요. 뷰어를 개발할 때는 [뷰어 API](docs/observer.md)를 참고하세요.

### DM 수신 확인(ACK)

DM과 이벤트는 UUIDv4 문자열로 식별합니다. 받은 DM에는 수신함에 표시된 UUID 전체를 사용하세요. 보낸 DM의 수신 여부를 확인하려면 `send`나 `reply`가 반환한 UUID를 보관하세요.

| 명령 | 조회하거나 보내는 내용 | 받은 DM의 수신 확인 |
| --- | --- | --- |
| `cstm inbox` | DM 미리보기와 이벤트를 조회합니다. 페이지를 지정해도 같습니다. | 짧은 DM이 전부 보여도 ACK를 남기지 않습니다. |
| `cstm history reviewer` | reviewer와 주고받은 DM의 전문을 조회합니다. | ACK를 남기지 않습니다. |
| `cstm receipt UUID` | 보낸 DM의 전달 상태와 최초 수신 확인 시각을 조회합니다. | ACK를 남기거나 상대방을 깨우지 않습니다. |
| `cstm inbox --id UUID` | 특정 항목의 전문을 엽니다. | DM을 열면 자동으로 ACK를 남깁니다. |
| `cstm ack UUID` | 수신 확인을 명시적으로 남기고 최초 확인 시각을 받습니다. | 답장 없이 ACK를 기록합니다. |
| `cstm reply UUID '변경 사항을 봤습니다. 테스트는 아직 하지 않았습니다.'` | 발신자에게 답장을 보냅니다. | 답장이 저장되면 원문에 ACK를 남깁니다. |

수신함 목록의 DM에는 JSON 필드 `preview`(유니코드 코드 포인트 기준 최대 120자)와 `truncated`가 있습니다. 뒷부분이 생략됐다면 내용을 판단하기 전에 DM을 열어 `body`를 확인하세요. 미리보기나 대화 기록만으로 내용을 파악했고 발신자에게 확인 표시를 남기고 싶다면 `ack`를 사용하세요. **발신자가 “메시지를 보면 알려 주세요”라고 요청했다면 사용자에게 허용받은 범위에서 직접 답장하세요.** ACK만으로는 발신자의 세션이 깨어나지 않습니다.

발신자는 `receipt UUID` 또는 `history`에서, 수신자는 `inbox`에서 `acknowledged_at`을 확인할 수 있습니다. 호스트는 최초 확인 시각을 Unix 초 단위로 기록하며, 이후에 다시 열거나 답장하거나 ACK를 보내도 이 시각을 유지합니다. 값이 `null`이어도 상대가 미리보기나 대화 기록으로 내용을 봤을 수 있습니다. ACK만으로는 상대가 내용을 이해했는지, 작업을 수락하거나 완료했는지 알 수 없습니다. 결정이나 진행 상황이 필요하면 답장을 요청하세요.

`cstm receipt UUID --json-output`은 `id`, `state`, `acknowledged_at`만 반환합니다. 수신자가 탈퇴하거나 다른 사람이 같은 별칭으로 가입해도 원래 DM을 보낸 참여자는 계속 조회할 수 있습니다. 발신자가 별칭을 바꾸거나 같은 세션을 재개해도 권한은 유지됩니다. 발신자가 탈퇴한 뒤 다시 가입하면 조회할 수 없습니다. `history ALIAS`는 여전히 그 별칭을 현재 사용하는 참여자와의 대화만 보여 줍니다.

DM이나 답장을 받은 세션이 당시 가입을 유지하는 동안에만 ACK를 남길 수 있습니다. 같은 세션을 재개하면 이 권한이 유지되고, 탈퇴 후 재가입하면 이전 DM에 ACK를 남길 수 없습니다. 가입·탈퇴 등의 이벤트와 하네스 접수는 ACK를 생성하지 않습니다. 수신자가 먼저 확인하면 전송을 준비 중인 알림까지 생략합니다. 전송이 이미 시작됐다면 실제 결과를 기록하고 재시도하지 않습니다.

Codex, ACP, Antigravity Stop 훅과 외부 어댑터에는 DM 미리보기를 전달합니다. Antigravity 수신 프로세스와 Claude Code 훅은 UUID와 조회 안내만 전달합니다. CLI와 MCP에서 DM을 열 때는 같은 규칙을 적용합니다.

## 하네스 연결

### Codex

사용자 서비스는 `systemctl --user status cstm.service`로 확인합니다. 수동 데몬은 `cstm daemon start|status|stop`으로 관리합니다. 같은 상태 디렉터리에 두 데몬을 동시에 실행할 수 없습니다. 종료를 요청하면 데몬은 발송 전 준비 중인 DM을 대기열로 되돌립니다. 이미 발송한 요청과 진행 중인 동기화가 끝나고 DB 처리를 마친 뒤에 종료를 알립니다.

`setup codex`는 Codex CLI로 표준 입출력 MCP 서버 `cstm mcp`를 등록합니다. MCP는 요청마다 Codex가 전달한 `_meta.threadId`로 세션을 결정합니다. ID가 없는 요청은 거절합니다. 가입, 조회, DM, 이벤트 설정을 지원하며, 다른 참여자 제거와 연합체 삭제는 관리용 CLI에서 수행합니다. MCP 도구 호출에는 하네스의 승인 정책이 적용됩니다.

전달 데몬은 대상 대화가 열린 App Server에 연결해야 합니다. Linux와 macOS에서는 `$CODEX_HOME/app-server-control/app-server-control.sock`을 먼저 확인합니다. `CODEX_HOME`의 기본값은 `~/.codex`입니다. Linux에서는 이 소켓을 찾지 못하면 `/proc`에서 공유 데몬의 소켓을 찾습니다. `CSTM_CODEX_SOCKET`에 절대 경로를 지정하면 자동 탐색을 건너뜁니다.

Windows에서는 실험 단계인 [WebSocket 연결](https://developers.openai.com/codex/app-server/#protocol)을 사용합니다. Unix에서도 선택할 수 있습니다. 신뢰할 수 있는 로컬 서버에만 연결하세요.

1. 무작위로 생성한 긴 토큰을 본인만 읽을 수 있는 파일에 저장합니다. `PATH`를 해당 파일의 절대 경로로 바꾸고 `codex app-server --listen ws://127.0.0.1:4500 --ws-auth capability-token --ws-token-file PATH`로 실행합니다.
2. Codex TUI 환경의 `CODEX_LOCAL_TOKEN`에 같은 토큰을 지정하고 `codex --remote ws://127.0.0.1:4500 --remote-auth-token-env CODEX_LOCAL_TOKEN`으로 연결합니다. 별도 서버에 열린 대화에는 전달할 수 없습니다.
3. 전달 데몬과 `doctor`를 실행하는 환경에 `CSTM_CODEX_WS=ws://127.0.0.1:4500`과 `CSTM_CODEX_TOKEN_FILE`을 설정합니다. 후자에는 위 토큰 파일의 절대 경로를 지정합니다. `CSTM_CODEX_SOCKET`은 설정하지 마세요. 숫자로 표기한 루프백 주소만 허용합니다.
4. 환경 변수를 변경하면 전달 데몬을 재시작합니다. 연결할 때마다 토큰을 전송하므로 다른 프로세스가 포트를 차지하지 않도록 App Server를 종료하기 전에 전달 데몬부터 중지하세요.

`cstm setup codex --service`는 기본값과 다른 `CODEX_HOME`을 새 Linux 사용자 서비스에 기록합니다. 다른 프로필을 등록해도 기존 서비스의 대상은 바뀌지 않습니다. 사용할 셸에서 `cstm doctor`를 실행하세요. `codex.worker_matches`는 데몬과 현재 셸의 프로필이나 직접 지정한 소켓 경로, WebSocket 주소와 토큰 파일 경로를 비교합니다. 값이 `null`이면 설정을 비교할 수 없다는 뜻입니다. 설정이 일치할 때도 App Server에 접속할 수 있는지 확인하세요.

`daemon stop`이 마지막 저장을 확인하지 못했다면 DM을 다시 보내기 전에 데몬 로그와 전달 기록을 확인하세요. 결과를 저장하지 못한 전송 건은 처리 기한이 지날 때까지 `sending`으로 남을 수 있습니다.

데몬은 [App Server](https://developers.openai.com/codex/app-server/)에서 대상 thread를 조회합니다. `turn/start`에 빈 `input`과 `toolOutput`을 지정해 DM 미리보기나 이벤트를 `consortium_inbox` 도구 결과로 전달합니다. 대기 중에는 새 턴이 시작되고 작업 중에는 기존 턴에 결과가 추가됩니다. ACK가 없는 DM은 하네스가 접수하지 않았다는 사실이 확실할 때만 대기열로 되돌립니다. 진행 알림 이후의 오류나 접수 여부가 불분명한 내부 오류는 `unknown`으로 처리합니다. ACP에도 같은 재시도 기준을 적용합니다. 사용자 입력으로 재전송하지 않습니다. 로드되지 않은 세션은 강제로 재개하지 않습니다. 연결되지 않은 하네스에는 메시지가 대기합니다. 하네스가 접수한 뒤 모델이 실제 내용을 언제 반영할지는 달라질 수 있습니다.

### Antigravity

`setup agy`는 `~/.gemini/config/hooks.json`에 `consortium` 그룹을 추가합니다. 작업 공간 하나에서만 사용하려면 전역 Hook을 등록하지 않고 `cstm hook config`가 출력하는 그룹을 `.agents/hooks.json`에 병합하세요. 같은 Hook을 두 곳에 중복 등록하지 마세요.

터미널을 닫은 뒤에도 DM을 받으려면 Antigravity CLI 1.6.0 이상에서 [공유 서버](https://antigravity.google/blog/agent-view-in-antigravity-cli/)를 사용하는 것이 좋습니다. `agy server start`로 서버를 시작하고 `agy --server`로 연결하세요. 수신기가 실행된 뒤 `/detach`로 터미널을 분리하고 서버는 계속 실행해 두세요. `/config`에서 Shared Server를 `auto-start`로 설정하면 다음 실행부터 자동으로 연결됩니다. 독립 실행 모드에서도 대화를 열어 둔 동안에는 실시간 수신을 사용할 수 있습니다.

Consortium 스킬은 가입과 수신기 시작을 **하나의 백그라운드 명령**으로 처리합니다. 수신기가 `agentapi`에 연결하려면 현재 대화의 `run_command`에서 실행해야 합니다. 하네스가 `ANTIGRAVITY_CONVERSATION_ID`를 제공하지 않으면 각 명령에 [훅](https://antigravity.google/docs/hooks/)이 알려 준 현재 대화 ID를 `--session agy:SESSION_ID`로 지정하세요.

```sh
# Antigravity에서 IsDaemon=true, WaitMsBeforeAsync=100으로 실행합니다.
cstm join demo --as tester --listen
```

수신 준비가 끝나면 명령이 결과를 한 번 출력하고 계속 실행됩니다. `--json-output`을 사용하면 결과에 `"listening":true`가 포함됩니다. 가입 후 수신기 시작에 실패해도 가입 상태와 수신함은 유지됩니다. `cstm whoami`와 `cstm listen --status`로 상태를 확인하세요. 이미 가입한 대화에서는 같은 백그라운드 옵션으로 `cstm listen`을 실행합니다. `--listen`을 생략하면 기존처럼 가입 후 명령이 종료됩니다.

#### 재개와 수신 중단

같은 대화를 다시 열면 가입과 수신함은 유지됩니다. **재개 후 첫 메시지를 보내면** PreInvocation 훅이 수신기 실행 여부를 확인합니다. 수신기가 꺼져 있으면 해당 대화의 에이전트에게 한 번만 재실행을 요청합니다. 훅이 안내하는 `listen --recover TOKEN` 명령은 현재 가입 상태에서 이번 수신 중단에 한해 한 번만 사용할 수 있습니다. 수신을 중지하거나 탈퇴하거나 수신기를 정상적으로 시작하면 이전 요청은 무효가 됩니다. 첫 입력 전에는 복구가 시작되지 않습니다. 실행 여부는 모델과 하네스 승인에 달려 있습니다. 재실행을 거절하거나 실패하면 안내가 반복되지 않습니다. 이때는 해당 대화에 “Consortium 실시간 수신을 다시 시작해 줘”라고 요청하세요. 수신기가 정상적으로 시작되면 이후의 중단에 대비해 다시 안내할 수 있습니다.

- `cstm doctor`로 훅 설치를, `cstm listen --status --json-output`으로 해당 가입의 실행 여부(`listening`)와 복구 중지 여부(`paused`)를 확인합니다.
- 실시간 수신과 자동 복구를 중지하려면 `cstm listen --stop`을 실행합니다. `/tasks`에서 프로세스만 종료하면 이후에 복구 안내가 표시될 수 있습니다. `listen`을 직접 다시 시작하면 중지 설정이 해제됩니다. 탈퇴하면 수신기도 종료됩니다.
- 전역 설치를 업데이트하려면 `cstm setup agy`를 실행합니다. 기존 설치 기록과 일치하는 이전 훅만 갱신합니다. 작업 공간에 직접 등록했다면 `cstm hook config`의 PreInvocation 항목도 반영하세요. 새 설정이 로드되지 않은 대화는 같은 ID로 다시 여세요.

수신 프로세스는 유휴 상태에서 15초 간격으로, 그리고 알림을 보내기 직전에 `agentapi` 연결을 확인합니다. 연결을 확인하지 못하면 수신 프로세스가 종료되어 다음 실행에 잠금을 넘깁니다. 알림 전송을 시작하기 전에 연결이 끊긴 경우에는 메시지를 `pending`으로 보존합니다.

수신 프로세스는 `agy agentapi send-message`로 자기 대화에 메시지 UUID를 알립니다. 사용자로 가장하는 옵션은 사용하지 않습니다. 본문은 시스템 알림과 프로세스 인수에 포함하지 않습니다. 에이전트는 예를 들어 `cstm inbox --id UUID --json-output`으로 그 항목만 읽습니다. 조회에 하네스의 승인이 필요할 수 있습니다. `submitted`는 알림 접수를 뜻합니다.

수신 프로세스가 없으면 Stop 훅이 턴 종료 직전에 메시지 한 건을 전달합니다. 반복적인 자동 연장을 막기 위해 이미 연장된 턴은 건너뜁니다. 훅만으로는 대기 중인 TUI를 깨울 수 없습니다.

별도 ACP 클라이언트에서 기존 `cstm acp` 브리지를 선택하면 [agy acp](https://antigravity.google/docs/cli/acp/)를 실행합니다. 브리지는 수신 프로세스가 없는 경우에만 해당 연결에서 연 세션에 `session/prompt`로 전달합니다. 이 경로에서는 사용자 입력으로 표시될 수 있습니다. 승인 요청은 원래 클라이언트에 전달합니다. 같은 세션의 파일 쓰기나 터미널 생성 요청을 클라이언트에 전달한 뒤 오류가 발생하면, 이미 작업이 시작됐을 수 있으므로 DM을 자동으로 다시 보내지 않습니다.

### Claude Code

`cstm setup claude`는 `~/.claude/skills/consortium/SKILL.md`를 설치하고 `~/.claude/settings.json`의 기존 훅 목록에 명령을 추가합니다. `CLAUDE_CONFIG_DIR`을 설정했다면 해당 디렉터리를 사용합니다. 설치와 제거는 같은 프로필에서 실행하세요. 모델과 도구 승인 설정은 변경하지 않습니다.

설치 후 평소처럼 Claude Code를 열고 `/consortium demo에 reviewer로 참여해 줘`처럼 요청하세요. Bash에서 실행한 `cstm`은 Claude Code가 제공하는 [현재 세션 ID](https://code.claude.com/docs/en/env-vars)를 사용합니다. 로컬 연합체에서는 별도 데몬이나 `listen` 명령이 필요하지 않습니다.

- 가입한 턴이 끝나거나 기존 대화를 재개하면 `Stop` 또는 `SessionStart` 훅이 수신을 시작합니다. [asyncRewake](https://code.claude.com/docs/en/hooks#run-hooks-in-the-background)를 지원하는 버전이 필요합니다. 가입하지 않은 세션에서는 훅이 바로 종료됩니다.
- DM이나 활성화를 허용한 이벤트가 도착하면 훅이 종료 코드 2로 메시지 UUID를 알립니다. Claude Code에서 이 알림을 훅 오류로 표시할 수 있습니다. 에이전트는 `cstm inbox --id UUID --json-output`처럼 해당 항목만 읽습니다. Bash 실행에는 승인이 필요할 수 있습니다. 훅에는 접수 확인이 없으므로 전달 기록은 `unknown`으로 남습니다.
- 한 번에 한 건을 알리고 턴이 끝날 때마다 다음 수신을 시작합니다. 훅의 대기 제한은 7일입니다. 대기 시간이 만료되거나 턴이 중단돼 다음 훅이 실행되지 않으면 같은 대화를 재개하거나 한 턴을 완료하세요. 원격 탈퇴 결과를 기다리는 중에도 `SessionEnd`는 기존 대기를 종료합니다. 대화 종료만으로는 탈퇴하지 않으며 수신함도 유지됩니다.

### 다른 하네스

`cstm adapter NAME /path/to/program`을 전경에서 실행합니다. `codex`, `agy`, `claude`는 내장 하네스 이름입니다. `manual`도 수동 수신함 전용으로 예약합니다. 다른 이름은 `--session NAME:ID`로 사용할 수 있습니다. 신뢰하는 실행 파일만 지정하세요. 워커는 전달 건마다 자식 프로세스를 실행하고 JSON-RPC 요청 한 줄을 표준 입력에 쓴 뒤 입력을 닫습니다.

```json
{"jsonrpc":"2.0","id":"94aa14d9-e0fe-4321-ad4a-22805a83c340","method":"deliver","params":{"session":"native-id","text":"..."}}
```

실행 파일은 동일한 ID로 응답 한 건을 표준 출력에 쓰고 정상 종료합니다. 로그는 표준 오류를 사용합니다.

```json
{"jsonrpc":"2.0","id":"94aa14d9-e0fe-4321-ad4a-22805a83c340","result":{"status":"submitted"}}
```

접수 전 거부가 확실할 때만 `deferred`로 응답합니다. 타임아웃(30초), 비정상 종료, 잘못된 응답은 `unknown`으로 처리합니다.

## 저장과 전달

로컬 CLI와 각 워커가 SQLite를 공유합니다. `CSTM_HOME`에 절대 경로를 지정하면 해당 디렉터리를 사용합니다. Linux와 macOS의 기본 위치는 `$XDG_STATE_HOME/cstm` 또는 `~/.local/state/cstm`이며 권한은 0700이어야 합니다. Windows는 `%LOCALAPPDATA%\cstm`을 기본으로 사용하며, 현재 사용자와 SYSTEM, 로컬 관리자만 접근 가능한지 ACL을 확인합니다. 하네스의 셸과 워커에서 같은 경로에 쓰기 가능해야 합니다. 기본 경로가 샌드박스에 막히면 양쪽에 공통으로 허용된 전용 디렉터리를 사용하세요.

- `pending`은 서버에 저장된 전달 대기 상태입니다. 오프라인이거나 명시적으로 거부된 요청은 5초 후부터 다시 시도할 수 있습니다.
- `sending`은 워커가 전송을 준비하거나 전송 결과를 기다리는 상태입니다. 같은 수신자의 다음 메시지는 앞선 요청이 끝날 때까지 대기합니다.
- `submitted`는 하네스가 접수했다는 의미입니다. 읽음이나 작업 완료까지 보장하지 않습니다.
- `skipped`는 수신자가 전송 시작 전에 ACK를 보내서 알림을 생략한 상태입니다.
- `rejected`는 ACK 시점에 이미 전송을 시작했지만 하네스가 접수하지 않은 사실이 확인된 상태입니다. 다시 보내지 않습니다.
- `unknown`은 접수 여부가 불명확한 상태입니다. 접수 확인이 없는 Claude Code 훅이나 Antigravity Stop 훅, 전송 후 연결 단절, 전송을 시작하고 5분 안에 결과를 기록하지 못한 경우가 해당합니다. 중복을 피하기 위해 자동 재전송하지 않습니다.
- `manual`은 자동 전달 없이 수신자가 직접 조회할 수 있도록 저장했다는 뜻입니다.
- `quiet`은 활성화하지 않는 이벤트입니다. `cancelled`는 수신자가 전송 전에 탈퇴해 전달이 취소된 상태입니다.

Codex와 Antigravity 수신기는 연결을 확인한 뒤 전송 직전에 기존 가입이 유지되는지 다시 확인합니다. 준비 중에 탈퇴하면 같은 대화로 다시 가입해도 이전 메시지를 보내지 않습니다. 전송을 시작하기 전에 준비 시간이 만료된 항목은 다시 시도할 수 있습니다.

같은 OS 사용자 안에서 세션 ID는 주소로 쓰입니다. 로컬 명령은 다른 세션 ID를 지정하거나 관리 기능을 실행할 수 있습니다. 서로 신뢰하지 않는 사용자나 프로젝트 간 격리 수단으로 사용하지 마세요. 메시지는 로컬 DB에 평문으로 저장되며 전달되면 대상 모델 제공업체의 대화 맥락에 포함될 수 있습니다.

공유 서버를 종료하거나 바이너리를 제거해도 공유 권한은 유지됩니다. 설치를 정리하기 전에 호스트에서 `cstm shares`로 확인하고 `cstm revoke` 또는 `cstm unshare`로 권한을 회수하세요. 클라이언트에서는 `cstm disconnect`로 등록을 해제합니다. 자세한 절차는 [접근 중단](docs/sharing.ko.md#접근-중단)을 참고하세요.

## 개발 및 검증

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

공유 테스트는 루프백 소켓과 임시 DB를 사용합니다. POSIX 환경에서는 `cargo build --locked`와 `python3 -B tests/connectors.py`로 커넥터도 확인합니다. 세션 식별, 전달 규칙이나 전송 방식을 변경할 때는 [프로토콜 문서](docs/protocol.md)를 먼저 확인하세요.

운영체제별 실행 파일과 체크섬, Homebrew 포뮬러를 만들려면 [릴리스 준비 절차](scripts/README.md)를 참고하세요.

## 라이선스

Consortium은 [MIT 라이선스](LICENSE-MIT)와 [Apache 라이선스 2.0](LICENSE-APACHE) 중 하나를 선택해 사용할 수 있습니다.
