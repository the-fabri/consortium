// Two independent state directories communicate only via the loopback listener.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Output, Stdio},
};
use tempfile::TempDir;

struct Device(TempDir);

impl Device {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn command(&self, sid: &str) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cstm"));
        c.env("CSTM_HOME", self.0.path().join("state"))
            .args(["--json-output", "--session", sid]);
        c
    }
    fn ok(&self, sid: &str, args: &[&str]) -> Value {
        let out = self.command(sid).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn reject(&self, sid: &str, args: &[&str]) {
        let out = self.command(sid).args(args).output().unwrap();
        assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
        assert!(serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"].is_string());
    }
    fn share(&self, manual: bool) -> (String, i64) {
        let file = self
            .0
            .path()
            .join("state")
            .join(if manual { "bot.key" } else { "test.invite" });
        let mut args = vec!["share", "work", "--out", file.to_str().unwrap()];
        if manual {
            args.push("--manual")
        }
        let v = self.ok("mock:admin", &args);
        (
            file.to_string_lossy().into_owned(),
            v["id"].as_i64().unwrap(),
        )
    }
    fn server(&self) -> Server {
        let mut child = self
            .command("mock:admin")
            .args(["serve", "--listen", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let url = serde_json::from_str::<Value>(&line).unwrap()["listening"]
            .as_str()
            .unwrap()
            .to_owned();
        Server(child, url)
    }
    fn hook(&self, sid: &str) -> Output {
        let mut hook = self
            .command(sid)
            .args(["hook", "stop"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            hook.stdin.take().unwrap(),
            "{}",
            json!({"conversationId":sid.strip_prefix("agy:").unwrap()})
        )
        .unwrap();
        hook.wait_with_output().unwrap()
    }
}
struct Server(Child, String);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pair() -> (Device, Device, Server) {
    let host = Device::new();
    let client = Device::new();
    let id = "agy:one";
    host.ok(id, &["create", "private"]);
    host.ok(id, &["create", "work"]);
    host.ok(id, &["join", "work", "--as", "alice"]);
    let (invite, _) = host.share(false);
    let server = host.server();
    client.ok(id, &["create", "work"]);
    let connect = |n| ["connect", n, "--server", &server.1, "--invite", &invite];
    client.reject(id, &connect("work"));
    client.ok(id, &connect("remote"));
    client.reject(id, &connect("again"));
    client.reject(id, &["whoami"]);
    client.ok(id, &["join", "remote", "--as", "bob"]);
    (host, client, server)
}

#[test]
fn account_connection_is_scoped_but_sessions_join_independently() {
    let (h, c, server) = pair();
    let sid = "agy:one";
    let other = "manual:another";
    let rooms = c.ok(sid, &["list"]);
    assert_eq!(
        rooms,
        json!([{"name":"remote","location":"remote"},{"name":"work","members":0}])
    );
    assert_eq!(
        c.ok(sid, &["whoami"]),
        json!({"session":sid,"consortium":"remote","alias":"bob"})
    );
    c.reject(sid, &["join", "work", "--as", "bob"]);
    c.reject(sid, &["remove", "remote", "alice"]);
    c.reject(sid, &["delete", "remote", "--confirm"]);
    c.reject(other, &["join", "remote", "--as", "alice"]);
    c.ok(other, &["join", "remote", "--as", "charlie"]);
    assert_eq!(h.ok(sid, &["members"]).as_array().unwrap().len(), 3);
    let sent = c.ok(sid, &["send", "alice", "please review"]);
    let id = sent["id"].to_string();
    assert_eq!(
        h.ok(sid, &["inbox", "--id", &id])[0]["body"],
        "please review"
    );
    c.reject(other, &["reply", &id, "not mine"]);
    h.ok(sid, &["reply", &id, "done"]);
    assert_eq!(c.ok(sid, &["history", "alice"])[1]["reply_to"], sent["id"]);
    c.ok(sid, &["rename", "bob2"]);
    c.ok(other, &["leave"]);
    c.ok(other, &["join", "work", "--as", "local"]);
    c.ok(sid, &["disconnect", "remote"]);
    c.reject(sid, &["whoami"]);
    assert_eq!(h.ok(sid, &["members"]).as_array().unwrap().len(), 1);
    assert_eq!(h.ok(sid, &["shares"]), json!([]));
    assert_eq!(c.ok(other, &["whoami"])["alias"], "local");
    drop(server);
}

#[test]
fn both_machines_can_host_and_receive_even_when_names_and_message_ids_collide() {
    let (a, b, _first) = pair();
    let local = "agy:one";
    let second = "agy:two";
    b.ok(second, &["join", "work", "--as", "alice"]);
    let (invite, _) = b.share(false);
    let server = b.server();
    a.ok(
        local,
        &[
            "connect", "remote", "--server", &server.1, "--invite", &invite,
        ],
    );
    a.ok(second, &["join", "remote", "--as", "bob"]);

    let first = a.ok(local, &["send", "bob", "from A"]);
    let other = b.ok(second, &["send", "bob", "from B"]);
    assert_eq!(first["id"], other["id"]);
    for (client, sid, expected) in [(&a, second, "from B"), (&b, local, "from A")] {
        assert_eq!(client.ok(sid, &["sync", "remote"])["imported"], 1);
        let output: Value = serde_json::from_slice(&client.hook(sid).stdout).unwrap();
        assert!(output["reason"].as_str().unwrap().contains(expected));
        client.ok(sid, &["sync", "remote"]);
    }
    for (host, sid) in [(&a, local), (&b, second)] {
        assert_eq!(host.ok(sid, &["history", "bob"])[0]["state"], "unknown");
    }
    a.ok(local, &["unshare", "work"]);
    b.reject(local, &["inbox"]);
    a.ok(
        second,
        &["reply", &other["id"].to_string(), "still connected"],
    );
    assert_eq!(
        b.ok(second, &["history", "bob"])[1]["body"],
        "still connected"
    );
}

#[test]
fn durable_import_uses_host_ids_and_does_not_redeliver_after_receipt_loss() {
    let (h, c, _server) = pair();
    let sid = "agy:one";
    let sent = h.ok(sid, &["send", "bob", "offline"]);
    let id = sent["id"].to_string();
    assert_ne!(id, "1");
    // Only the originating machine owns this session despite identical IDs.
    assert_eq!(h.ok(sid, &["inbox", "--id", &id]), json!([]));
    assert_eq!(c.ok(sid, &["sync", "remote"])["imported"], 1);
    assert_eq!(c.ok(sid, &["sync", "remote"])["imported"], 0);
    let delivery = c.hook(sid);
    let result: Value = serde_json::from_slice(&delivery.stdout).unwrap();
    assert_eq!(result["decision"], "continue");
    let reason = result["reason"].as_str().unwrap();
    assert!(reason.contains(&format!("reply {id}.")) && reason.contains("offline"));
    assert_eq!(c.ok(sid, &["inbox", "--id", &id])[0]["body"], "offline");
    assert_eq!(c.ok(sid, &["sync", "remote"])["imported"], 0);
    assert_eq!(h.ok(sid, &["history", "bob"])[0]["state"], "unknown");
    assert_eq!(
        serde_json::from_slice::<Value>(&c.hook(sid).stdout).unwrap(),
        json!({})
    );
    c.ok(sid, &["reply", &id, "thanks"]);
    h.ok(sid, &["send", "bob", "old"]);
    c.ok(sid, &["sync", "remote"]);
    h.ok(sid, &["remove", "work", "bob"]);
    c.ok(sid, &["sync", "remote"]);
    c.ok("agy:new", &["join", "remote", "--as", "bob"]);
    assert_eq!(c.ok("agy:new", &["inbox"]), json!([]));
    assert_eq!(
        serde_json::from_slice::<Value>(&c.hook(sid).stdout).unwrap(),
        json!({})
    );
}

#[test]
fn manual_credentials_are_room_bound_and_revocation_is_immediate() {
    let (h, c, server) = pair();
    let sid = "agy:one";
    let (file, grant) = h.share(true);
    let key = fs::read_to_string(file).unwrap();
    let call = |path: &str, data: Value| {
        let mut response = ureq::post(format!("{}{path}", server.1))
            .config()
            .http_status_as_error(false)
            .build()
            .header("Authorization", format!("Bearer {}", key.trim()))
            .send_json(data)
            .unwrap();
        let status = response.status().as_u16();
        let v = response
            .body_mut()
            .read_json::<Value>()
            .unwrap_or(Value::Null);
        (status, v)
    };
    assert_eq!(call("/v1/link", json!({"op":"connect"})).0, 401);
    assert_eq!(
        call("/v1/manual", json!({"action":"list"})).1,
        json!([{"name":"work","members":2}])
    );
    assert_eq!(
        call(
            "/v1/manual",
            json!({"action":"join","name":"private","alias":"eve"})
        )
        .0,
        400
    );
    assert_eq!(
        call(
            "/v1/manual",
            json!({"action":"join","name":"work","alias":"bot"})
        )
        .0,
        200
    );
    let sent = c.ok(sid, &["send", "bot", "manual check"]);
    assert_eq!(sent["state"], "manual");
    let req = |args: Value| json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"consortium","_meta":{"threadId":"one"},"arguments":args}});
    let (_, result) = call(
        "/mcp",
        req(json!({"action":"inbox","id":sent["id"],"session":"agy:one"})),
    );
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap()[0]["body"],
        "manual check"
    );
    assert_eq!(
        call("/mcp", req(json!({"action":"create","name":"new"}))).1["result"]["isError"],
        true
    );
    assert_eq!(
        call(
            "/v1/manual",
            json!({"action":"reply","id":sent["id"],"body":"reply"})
        )
        .0,
        200
    );
    assert_eq!(c.ok(sid, &["history", "bot"])[1]["body"], "reply");
    h.ok(sid, &["revoke", "work", &grant.to_string()]);
    assert_eq!(call("/mcp", req(json!({"action":"inbox"}))).0, 401);
    assert_eq!(c.ok(sid, &["members"]).as_array().unwrap().len(), 2);
    h.ok(sid, &["unshare", "work"]);
    c.reject(sid, &["inbox"]);
    c.reject(sid, &["send", "alice", "denied"]);
    c.ok(sid, &["disconnect", "remote", "--forget"]);
    assert_eq!(h.ok(sid, &["whoami"])["alias"], "alice");
    assert_eq!(h.ok(sid, &["members"]).as_array().unwrap().len(), 1);
}
