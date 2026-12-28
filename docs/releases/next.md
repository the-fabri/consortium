## Linux user service upgrades

**Upgrading from v0.3.0.** The existing worker cannot detect its replacement. After installing this release, repeat your original setup command with `--service` once in the same account, installation path and Codex profile.

- For Codex alone, run `cstm setup codex --service`.
- For all three integrations, run `cstm setup --service`.

This command starts a stopped service. If you want to keep it stopped, wait until you need it. Setup checks the recorded unit and running worker before restarting. It leaves standalone workers and customized units alone.

Run `cstm doctor` to confirm automatic updates are enabled. Future `brew upgrade cstm` runs refresh the active worker after it finishes in-flight deliveries and synchronization. Reopen client sessions to use the new MCP process.

## Linux 사용자 서비스 업데이트

**v0.3.0에서 업데이트할 때**는 새 실행 파일을 설치한 뒤 기존 계정과 설치 경로, Codex 프로필에서 사용하던 설정 명령에 `--service`를 붙여 한 번 실행하세요. 기존 데몬에는 실행 파일 교체를 감지하는 기능이 없습니다.

- Codex만 등록했다면 `cstm setup codex --service`를 실행하세요.
- 세 하네스를 모두 등록했다면 `cstm setup --service`를 실행하세요.

이 명령은 중지한 서비스도 시작합니다. 중지 상태를 유지하려면 다음에 서비스가 필요할 때 실행하세요. 재시작 전에 설치 기록과 실행 중인 데몬을 확인합니다. 수동 데몬과 사용자가 수정한 서비스는 그대로 둡니다.

`cstm doctor`에서 자동 전환이 활성화됐는지 확인하세요. 다음부터는 `brew upgrade cstm`을 실행하면 데몬이 진행 중인 전달과 동기화를 마친 뒤 새 버전으로 전환됩니다. 기존 세션에서 새 MCP 프로세스를 사용하려면 세션을 다시 여세요.
