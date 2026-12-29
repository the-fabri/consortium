// Two independent state directories communicate only via the loopback listener.
#[path = "sharing/observer.rs"]
mod observer;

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
    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.0.path().join("state/state.sqlite")).unwrap()
    }
    fn state(&self, message: &Value) -> String {
        self.db()
            .query_row(
                "SELECT state FROM messages WHERE uuid=?",
                [message["id"].as_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap()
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
        self.agy_hook(sid, "stop")
    }
    fn agy_hook(&self, sid: &str, action: &str) -> Output {
        let mut hook = self
            .command(sid)
            .args(["hook", action])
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

#[tokio::test]
async fn daemon_does_not_acknowledge_stop_while_a_sync_can_still_write() {
    use axum::{Json, Router, routing::post};
    use std::{sync::Arc, time::Duration};
    use tokio::{
        net::TcpListener,
        sync::Notify,
        time::{sleep, timeout},
    };
    let (_host, client, _server) = pair();
    let sid = "agy:one";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v2/link", listener.local_addr().unwrap());
    client
        .db()
        .execute("UPDATE links SET endpoint=?", [endpoint])
        .unwrap();
    let arrived = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let handler = {
        let arrived = arrived.clone();
        let release = release.clone();
        move |Json(req): Json<Value>| async move {
            arrived.notify_one();
            release.notified().await;
            Json(
                json!({"entries":[{"active":true,"handle":req["entries"][0]["handle"],
                "message":{"id":uuid::Uuid::new_v4(),"from":"alice","to":"bob","kind":"dm","body":"late","created":1}}]}),
            )
        }
    };
    let stub = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/v2/link", post(handler)))
            .await
            .unwrap();
    });
    let spawn = |action: &str| {
        tokio::process::Command::from(client.command(sid))
            .args(["daemon", action])
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    timeout(Duration::from_secs(8), async {
        let mut worker = spawn("run");
        arrived.notified().await;
        let mut stop = spawn("stop");
        sleep(Duration::from_millis(400)).await;
        assert!(stop.try_wait().unwrap().is_none());
        assert_eq!(client.ok(sid, &["daemon", "status"])["running"], true);
        release.notify_one();
        assert!(stop.wait().await.unwrap().success());
        assert!(worker.wait().await.unwrap().success());
        assert_eq!(client.ok(sid, &["daemon", "status"])["running"], false);
        assert_eq!(
            client
                .db()
                .query_row("SELECT count(*) FROM inbound", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    })
    .await
    .unwrap();
    stub.abort();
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
    let id = sent["id"].as_str().unwrap().to_owned();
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
fn pages_use_membership_scoped_cursors_and_a_stable_upper_bound() {
    let (host, client, _server) = pair();
    let sid = "agy:one";
    for n in 0..35 {
        host.ok(sid, &["send", "bob", &format!("m{n}")]);
    }
    let page = client.ok(sid, &["history", "alice", "--limit", "32"]);
    assert_eq!(page["items"].as_array().unwrap().len(), 32);
    assert_eq!(page["next"], page["items"][31]["id"]);
    let after = page["next"].as_str().unwrap();
    let through = page["through"].as_str().unwrap();
    let late = host.ok(sid, &["send", "bob", "late"]);
    let tail = client.ok(
        sid,
        &["history", "alice", "--after", after, "--through", through],
    );
    assert_eq!(tail["items"].as_array().unwrap().len(), 3);
    assert_eq!(tail["items"][2]["id"], through);
    assert!(tail["next"].is_null());
    let latest = client.ok(sid, &["inbox", "--limit", "2", "--latest"]);
    assert_eq!(latest["items"][0]["id"], through);
    assert_eq!(latest["items"][1]["id"], late["id"]);
    let all = client.ok(sid, &["inbox"]);
    assert_eq!(all.as_array().unwrap().len(), 36);
    let history = client.ok(sid, &["history", "alice"]);
    assert_eq!(host.ok(sid, &["history", "bob"]), history);
    assert_eq!(history.as_array().unwrap().len(), 36);
    for (i, item) in all.as_array().unwrap().iter().enumerate() {
        assert_eq!(item["id"], history[i]["id"]);
        assert_eq!(item["preview"], history[i]["body"]);
        assert_eq!(item["truncated"], false);
        assert!(item.get("body").is_none());
        assert!(history[i]["acknowledged_at"].is_null());
    }
    assert_eq!(latest["items"][1], all[35]);
    host.reject(sid, &["inbox", "--after", after]);
    host.ok(sid, &["leave"]);
    host.ok("agy:replacement", &["join", "work", "--as", "alice"]);
    client.reject(
        sid,
        &["history", "alice", "--after", after, "--through", through],
    );
}

#[test]
fn opening_and_replying_confirm_only_the_original_remote_dm() {
    let (h, c, _server) = pair();
    let sid = "agy:one";
    h.ok("mock:third", &["join", "work", "--as", "carol"]);
    let events = c.ok(sid, &["inbox"]);
    let event = events[0]["id"].as_str().unwrap();
    assert_eq!(c.ok(sid, &["inbox", "--id", event]), events);
    c.reject(sid, &["ack", event]);
    let body = format!("{}hidden", "가".repeat(120));
    let dm = h.ok(sid, &["send", "bob", &body]);
    let id = dm["id"].as_str().unwrap();
    assert_eq!(c.ok(sid, &["sync", "remote"])["imported"], 1);
    let preview = &c.ok(sid, &["inbox", "--latest", "--limit", "1"])["items"][0];
    assert_eq!(preview["preview"], "가".repeat(120));
    assert_eq!(preview["truncated"], true);
    assert!(preview.get("body").is_none());
    assert!(c.ok(sid, &["history", "alice"])[0]["acknowledged_at"].is_null());
    let opened = &c.ok(sid, &["inbox", "--id", id])[0];
    assert_eq!(opened["body"], body);
    assert_eq!(opened["state"], "skipped");
    assert_eq!(c.state(&dm), "skipped");
    assert!(opened["acknowledged_at"].is_i64());
    assert_eq!(&h.ok(sid, &["history", "bob"])[0], opened);
    assert_eq!(&c.ok(sid, &["inbox", "--id", id])[0], opened);
    let other = h.ok(sid, &["send", "bob", "reply without opening"]);
    let id = other["id"].as_str().unwrap();
    c.ok(sid, &["sync", "remote"]);
    c.reject(sid, &["reply", id, " "]);
    assert_eq!(c.state(&other), "pending");
    assert!(c.ok(sid, &["inbox"])[2].get("ack_pending").is_none());
    assert!(h.ok(sid, &["history", "bob"])[1]["acknowledged_at"].is_null());
    let sent = c.ok(sid, &["reply", id, "ok"]);
    assert!(sent.get("ack").is_none());
    let history = h.ok(sid, &["history", "bob"]);
    assert_eq!(history[1]["state"], "skipped");
    assert_eq!(c.state(&other), "skipped");
    assert!(history[1]["acknowledged_at"].is_i64());
    assert_eq!(history[2]["reply_to"], id);
    assert_eq!(history[2]["id"], sent["id"]);
    assert!(history[2]["acknowledged_at"].is_null());
    assert_eq!(
        serde_json::from_slice::<Value>(&c.hook(sid).stdout).unwrap(),
        json!({})
    );
}

#[test]
fn final_receipts_survive_leave_or_disconnect_without_an_extra_poll() {
    for leave in [true, false] {
        let (h, c, _server) = pair();
        let sid = "agy:one";
        c.ok("fixture:other", &["join", "remote", "--as", "carol"]);
        let first = h.ok(sid, &["send", "bob", "via hook"]);
        let later = h.ok(sid, &["send", "bob", "still queued"]);
        let adapter = h.ok(sid, &["send", "carol", "via adapter"]);
        c.ok(sid, &["sync", "remote"]);
        assert!(c.hook(sid).status.success());
        assert_eq!(c.state(&first), "unknown");
        c.db()
            .execute(
                "UPDATE messages SET state='submitted' WHERE uuid=?",
                [adapter["id"].as_str().unwrap()],
            )
            .unwrap();
        c.ok(sid, &["reply", first["id"].as_str().unwrap(), "received"]);
        if leave {
            c.ok(sid, &["leave"]);
            assert_eq!(h.state(&adapter), "pending");
            c.ok("fixture:other", &["leave"]);
        } else {
            c.ok(sid, &["disconnect", "remote"]);
        }
        assert_eq!(h.state(&first), "unknown");
        assert_eq!(h.state(&later), "cancelled");
        assert_eq!(h.state(&adapter), "submitted");
    }
}

#[test]
fn remote_receipts_follow_the_sender_across_peer_departure_but_never_rejoin() {
    let (h, c, _server) = pair();
    let sid = "agy:one";
    let sent = c.ok(sid, &["send", "alice", "question"]);
    let id = sent["id"].as_str().unwrap();
    assert_eq!(
        c.ok(sid, &["receipt", id]),
        json!({"id":id,"state":"pending","acknowledged_at":null})
    );
    h.reject(sid, &["receipt", id]);
    let reply = h.ok(sid, &["reply", id, "answer"]);
    let reply_id = reply["id"].as_str().unwrap();
    c.ok(sid, &["sync", "remote"]);
    c.reject(sid, &["receipt", reply_id]);
    assert!(h.ok(sid, &["receipt", reply_id])["acknowledged_at"].is_null());
    let at = h.ok(sid, &["history", "bob"])[0]["acknowledged_at"].clone();
    assert!(at.is_i64());
    h.ok(sid, &["leave"]);
    let expected = json!({"id":id,"state":"skipped","acknowledged_at":at});
    assert_eq!(c.ok(sid, &["receipt", id]), expected);
    h.ok(sid, &["join", "work", "--as", "alice"]);
    h.reject(sid, &["receipt", reply_id]);
    assert_eq!(c.ok(sid, &["history", "alice"]), json!([]));
    assert_eq!(c.ok(sid, &["receipt", id]), expected);
    c.ok(sid, &["leave"]);
    c.ok(sid, &["join", "remote", "--as", "bob"]);
    c.reject(sid, &["receipt", id]);
}

#[test]
fn sync_can_report_an_expired_attempt_and_fetch_the_next_dm_without_a_worker() {
    let (h, c, _server) = pair();
    let sid = "agy:one";
    let first = h.ok(sid, &["send", "bob", "interrupted"]);
    let second = h.ok(sid, &["send", "bob", "next"]);
    c.ok(sid, &["sync", "remote"]);
    c.db()
        .execute(
            "UPDATE messages SET state='sending',due=0 WHERE uuid=?",
            [first["id"].as_str().unwrap()],
        )
        .unwrap();
    c.ok(sid, &["sync", "remote"]);
    assert_eq!(c.state(&first), "unknown");
    assert_eq!(h.state(&first), "unknown");
    assert_eq!(c.state(&second), "pending");
}

#[test]
fn revocation_distinguishes_an_unconfirmed_offer_from_the_rest_of_the_queue() {
    let (h, c, _server) = pair();
    let sid = "agy:one";
    let first = h.ok(sid, &["send", "bob", "offered"]);
    let second = h.ok(sid, &["send", "bob", "queued"]);
    c.ok(sid, &["sync", "remote"]);
    h.ok(sid, &["unshare", "work"]);
    assert_eq!(h.state(&first), "unknown");
    assert_eq!(h.state(&second), "cancelled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resumed_delivery_survives_late_departures_and_retries() {
    use axum::{Json, Router, http::StatusCode, routing::post};
    use tokio::{net::TcpListener, sync::mpsc};

    // Capture the actual requests. A proxy can time out and forward them in
    // either order long after a separate process has resumed delivery.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}/v2/link", listener.local_addr().unwrap());
    let (sent, mut delayed) = mpsc::unbounded_channel();
    let handler = move |Json(req): Json<Value>| async move {
        sent.send(req).unwrap();
        StatusCode::SERVICE_UNAVAILABLE
    };
    let stub = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/v2/link", post(handler)))
            .await
            .unwrap();
    });
    for args in [&["leave"][..], &["disconnect", "remote"]] {
        let (h, c, server) = pair();
        let sid = "agy:one";
        let db = c.db();
        let key: String = db
            .query_row("SELECT credential FROM links", [], |r| r.get(0))
            .unwrap();
        let endpoint = format!("{}/v2/link", server.1);
        let dm = h.ok(sid, &["send", "bob", "check this"]);
        c.ok(sid, &["sync", "remote"]);
        db.execute("UPDATE links SET endpoint=?", [&proxy]).unwrap();
        c.reject(sid, args);
        c.reject(sid, args);
        let first = delayed.try_recv().unwrap();
        let retry = delayed.try_recv().unwrap();
        assert_eq!(first["receipts"][0]["state"], "cancelled");
        assert_ne!(first["departure"], retry["departure"]);
        c.reject(sid, &["sync", "remote"]);
        assert_eq!(delayed.try_recv().unwrap()["op"], "resume");
        assert_eq!(
            serde_json::from_slice::<Value>(&c.hook(sid).stdout).unwrap(),
            json!({})
        );
        db.execute("UPDATE links SET endpoint=?", [&endpoint])
            .unwrap();
        c.ok(sid, &["sync", "remote"]);
        assert!(c.hook(sid).status.success());
        assert_eq!(c.state(&dm), "unknown");
        let mut legacy = first.clone();
        legacy.as_object_mut().unwrap().remove("departure");
        for req in [retry, first, legacy] {
            let mut response = ureq::post(&endpoint)
                .config()
                .http_status_as_error(false)
                .proxy(None)
                .build()
                .header("Authorization", format!("Bearer {key}"))
                .send_json(req)
                .unwrap();
            assert_eq!(response.status().as_u16(), 400);
            assert_eq!(
                response.body_mut().read_json::<Value>().unwrap()["error"],
                "departure cancelled by sync"
            );
        }
        assert_eq!(c.ok(sid, &["whoami"])["alias"], "bob");
        c.ok(sid, &["sync", "remote"]);
        assert_eq!(h.state(&dm), "unknown");
        c.ok(sid, args);
        assert_eq!(h.ok(sid, &["members"]).as_array().unwrap().len(), 1);
    }
    stub.abort();
}

#[test]
fn unresolved_disconnect_prevents_the_first_join_until_sync() {
    let (_h, c, server) = pair();
    let sid = "agy:one";
    c.ok(sid, &["leave"]);
    let db = c.db();
    db.execute(
        "UPDATE links SET endpoint=?",
        [format!("{}/offline", server.1)],
    )
    .unwrap();
    c.reject(sid, &["disconnect", "remote"]);
    db.execute(
        "UPDATE links SET endpoint=?",
        [format!("{}/v2/link", server.1)],
    )
    .unwrap();
    let join = ["join", "remote", "--as", "new"];
    c.reject(sid, &join);
    c.ok(sid, &["sync", "remote"]);
    c.ok(sid, &join);
}

#[test]
fn a_refused_first_connection_does_not_reserve_the_session() {
    let (_host, c, server) = pair();
    drop(server);
    let sid = "agy:new";
    c.reject(sid, &["join", "remote", "--as", "reader"]);
    c.ok(sid, &["join", "work", "--as", "reader"]);
}

#[test]
fn unresolved_joins_are_inert_and_late_requests_cannot_resurrect_them() {
    let (h, c, server) = pair();
    let db = c.db();
    let key: String = db
        .query_row("SELECT credential FROM links", [], |r| r.get(0))
        .unwrap();
    let endpoint = format!("{}/v2/link", server.1);
    for outcome in ["sync", "leave", "whoami", "lost-response"] {
        let sid = format!("agy:{outcome}");
        // This proxy path never reaches the host's join handler.
        db.execute(
            "UPDATE links SET endpoint=?",
            [format!("{}/offline", server.1)],
        )
        .unwrap();
        c.reject(&sid, &["join", "remote", "--as", outcome]);
        c.reject(&sid, &["join", "work", "--as", outcome]);
        let hook = c.agy_hook(&sid, "pre-invocation");
        assert!(hook.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&hook.stdout).unwrap(),
            json!({})
        );
        c.reject(&sid, &["listen", "--status"]);
        let handle:String=db.query_row("SELECT handle FROM bindings b JOIN members m ON m.id=b.member WHERE m.session=? AND m.active",[&sid],|r|r.get(0)).unwrap();
        db.execute("UPDATE links SET endpoint=?", [&endpoint])
            .unwrap();
        let delayed = || {
            ureq::post(&endpoint).config().http_status_as_error(false).build()
            .header("Authorization",format!("Bearer {key}"))
            .send_json(json!({"op":"call","handle":handle,"harness":"agy","args":{"action":"join","alias":outcome}}))
            .unwrap().status().as_u16()
        };
        match outcome {
            "sync" => {
                c.ok(&sid, &["sync", "remote"]);
            }
            "leave" => {
                c.ok(&sid, &["leave"]);
            }
            "whoami" => c.reject(&sid, &["whoami"]),
            _ => {
                assert_eq!(delayed(), 200);
                // A rejected retry says nothing about the first request.
                db.execute("UPDATE links SET credential=?", [&"0".repeat(64)])
                    .unwrap();
                c.reject(&sid, &["join", "remote", "--as", outcome]);
                c.reject(&sid, &["join", "work", "--as", outcome]);
                db.execute("UPDATE links SET credential=?", [&key]).unwrap();
                c.ok(&sid, &["sync", "remote"]);
                assert_eq!(c.ok(&sid, &["whoami"])["alias"], outcome);
                c.ok(&sid, &["leave"]);
            }
        }
        c.ok(&sid, &["join", "work", "--as", outcome]);
        assert_eq!(delayed(), 400);
    }
    assert_eq!(h.ok("agy:one", &["members"]).as_array().unwrap().len(), 2);
}

#[test]
fn loopback_import_preserves_uuid_without_suppressing_the_local_job() {
    let d = Device::new();
    let (a, b) = ("mock:author", "agy:reader");
    d.ok(a, &["create", "work"]);
    d.ok(a, &["join", "work", "--as", "author"]);
    let (invite, _) = d.share(false);
    let server = d.server();
    d.ok(
        b,
        &[
            "connect",
            "local-copy",
            "--server",
            &server.1,
            "--invite",
            &invite,
        ],
    );
    d.ok(b, &["join", "local-copy", "--as", "reader"]);
    let message = d.ok(a, &["send", "reader", "same database"]);
    let uuid = message["id"].as_str().unwrap();
    assert_eq!(d.ok(b, &["sync", "local-copy"])["imported"], 1);
    assert!(String::from_utf8_lossy(&d.hook(b).stdout).contains(uuid));
    assert_eq!(d.ok(b, &["sync", "local-copy"])["imported"], 0);
    let history = d.ok(a, &["history", "reader"]);
    assert_eq!(history[0]["id"], uuid);
    assert_eq!(history[0]["state"], "unknown");
}

#[test]
fn old_notification_never_targets_a_new_host_for_the_same_session() {
    let (host, client, _server) = pair();
    let sid = "agy:one";
    let old = host.ok(sid, &["send", "bob", "first host"]);
    client.ok(sid, &["sync", "remote"]);
    let old_id = old["id"].as_str().unwrap();
    assert!(String::from_utf8_lossy(&client.hook(sid).stdout).contains(old_id));
    client.ok(sid, &["leave"]);
    client.ok("agy:other", &["join", "work", "--as", "alice"]);
    client.ok(sid, &["join", "work", "--as", "bob"]);
    let new = client.ok("agy:other", &["send", "bob", "second host"]);
    let new_id = new["id"].as_str().unwrap();
    assert_ne!(old_id, new_id);
    assert_eq!(client.ok(sid, &["inbox", "--id", old_id]), json!([]));
    client.reject(sid, &["reply", old_id, "private"]);
    client.ok(sid, &["reply", new_id, "intended"]);
    let history = client.ok("agy:other", &["history", "bob"]);
    assert_eq!(history.as_array().unwrap().len(), 2);
    assert_eq!(history[1]["reply_to"], new_id);
    assert_eq!(history[1]["body"], "intended");
}

#[test]
fn both_machines_can_host_and_receive_even_when_names_and_row_numbers_collide() {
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
    assert_ne!(first["id"], other["id"]);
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
        &["reply", other["id"].as_str().unwrap(), "still connected"],
    );
    assert_eq!(
        b.ok(second, &["history", "bob"])[1]["body"],
        "still connected"
    );
}

#[test]
fn ack_is_scoped_to_the_receiving_membership_even_on_loopback() {
    let d = Device::new();
    let (a, b) = ("mock:writer", "agy:reader");
    d.ok(a, &["create", "work"]);
    d.ok(a, &["join", "work", "--as", "writer"]);
    let (invite, _) = d.share(false);
    let server = d.server();
    d.ok(
        b,
        &[
            "connect", "copy", "--server", &server.1, "--invite", &invite,
        ],
    );
    d.ok(b, &["join", "copy", "--as", "reader"]);
    let dm = d.ok(a, &["send", "reader", "loopback"]);
    let id = dm["id"].as_str().unwrap();
    d.ok(b, &["sync", "copy"]);
    d.reject(a, &["ack", id]);
    let result = d.ok(b, &["ack", id]);
    assert_eq!(
        serde_json::from_slice::<Value>(&d.hook(b).stdout).unwrap(),
        json!({})
    );
    let history = d.ok(a, &["history", "reader"]);
    assert_eq!(history[0]["state"], "skipped");
    assert_eq!(history[0]["acknowledged_at"], result["acknowledged_at"]);
}

// Delay a sync offer, interrupt a request, or drop only the host's reply.
// The CLI always talks to a real loopback host, using a fresh pair per test.
struct InterruptedLink {
    db: rusqlite::Connection,
    endpoint: String,
    proxy: String,
    offered: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
    stub: tokio::task::JoinHandle<()>,
}

impl InterruptedLink {
    async fn new(c: &Device, server: &Server) -> Self {
        use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};
        use std::sync::Arc;
        use tokio::{net::TcpListener, sync::Notify};

        let db = c.db();
        let key: String = db
            .query_row("SELECT credential FROM links", [], |r| r.get(0))
            .unwrap();
        let endpoint = format!("{}/v2/link", server.1);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}/v2/link", listener.local_addr().unwrap());
        let offered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let handler = {
            let offered = offered.clone();
            let release = release.clone();
            let endpoint = endpoint.clone();
            move |axum::extract::Path(fault): axum::extract::Path<String>,
                  Json(req): Json<Value>| {
                let (endpoint, key) = (endpoint.clone(), key.clone());
                let (offered, release) = (offered.clone(), release.clone());
                async move {
                    let delay_sync = fault == "delay-sync" && req["op"] == "sync";
                    if fault == "drop-request" {
                        return StatusCode::BAD_GATEWAY.into_response();
                    }
                    if fault == "delay-refusal" {
                        offered.notify_one();
                        release.notified().await;
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error":"join refused"})),
                        )
                            .into_response();
                    }
                    let fetch = req["args"]["action"] == "inbox";
                    let reply = tokio::task::spawn_blocking(move || {
                        ureq::post(&endpoint)
                            .config()
                            .proxy(None)
                            .build()
                            .header("Authorization", format!("Bearer {key}"))
                            .send_json(req)
                            .unwrap()
                            .body_mut()
                            .read_json::<Value>()
                            .unwrap()
                    })
                    .await
                    .unwrap();
                    if delay_sync {
                        offered.notify_one();
                        release.notified().await;
                    }
                    if delay_sync || (fetch && fault == "drop-ack") {
                        Json(reply).into_response()
                    } else {
                        // Lose the response after the host has processed the call.
                        StatusCode::BAD_GATEWAY.into_response()
                    }
                }
            }
        };
        let stub = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route("/v2/link/{fault}", post(handler)),
            )
            .await
            .unwrap();
        });

        Self {
            db,
            endpoint,
            proxy,
            offered,
            release,
            stub,
        }
    }

    fn interrupt(&self, fault: &str) {
        let url = format!("{}/{fault}", self.proxy);
        self.db
            .execute("UPDATE links SET endpoint=?", [url])
            .unwrap();
    }

    fn reconnect(&self) {
        self.db
            .execute("UPDATE links SET endpoint=?", [&self.endpoint])
            .unwrap();
    }
}

impl Drop for InterruptedLink {
    fn drop(&mut self) {
        self.stub.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_join_refusal_releases_only_its_own_reservation() {
    let (_host, client, server) = pair();
    let link = InterruptedLink::new(&client, &server).await;
    for (sid, alias) in [("agy:retry", "bob"), ("agy:joined", "available")] {
        let join = ["join", "remote", "--as", alias];
        link.interrupt("delay-refusal");
        let delayed = tokio::process::Command::from(client.command(sid))
            .args(join)
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), link.offered.notified())
            .await
            .unwrap();
        link.reconnect();
        if alias == "bob" {
            client.reject(sid, &join);
            client.reject(sid, &["join", "work", "--as", "local"]);
        } else {
            client.ok(sid, &join);
        }
        link.release.notify_one();
        let out = delayed.wait_with_output().await.unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("join refused"));
        if alias == "bob" {
            client.ok(sid, &["join", "work", "--as", "local"]);
        } else {
            assert_eq!(client.ok(sid, &["whoami"])["alias"], alias);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_offers_and_lost_ack_responses_never_wake_the_recipient() {
    use std::time::Duration;
    use tokio::time::timeout;
    let (h, c, server) = pair();
    let sid = "agy:one";
    let link = InterruptedLink::new(&c, &server).await;
    let first = h.ok(sid, &["send", "bob", "delayed offer"]);
    link.interrupt("delay-sync");
    let sync = tokio::process::Command::from(c.command(sid))
        .args(["sync", "remote"])
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    timeout(Duration::from_secs(5), link.offered.notified())
        .await
        .unwrap();
    link.reconnect();
    c.ok(sid, &["inbox", "--id", first["id"].as_str().unwrap()]);
    link.release.notify_one();
    let result = sync.wait_with_output().await.unwrap();
    assert!(result.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap()["imported"],
        0
    );
    assert_eq!(h.state(&first), "skipped");
    let second = h.ok(sid, &["send", "bob", "lost response"]);
    let id = second["id"].as_str().unwrap();
    c.ok(sid, &["sync", "remote"]);
    link.interrupt("drop-response");
    // Losing the body must not create an ACK or suppress this offer.
    c.reject(sid, &["inbox", "--id", id]);
    assert_eq!(h.state(&second), "pending");
    assert!(h.ok(sid, &["history", "bob"])[1]["acknowledged_at"].is_null());
    c.reject(sid, &["ack", id]);
    assert_eq!(h.state(&second), "skipped");
    assert_eq!(
        serde_json::from_slice::<Value>(&c.hook(sid).stdout).unwrap(),
        json!({})
    );
    link.reconnect();
    let third = h.ok(sid, &["send", "bob", "next"]);
    assert_eq!(c.ok(sid, &["sync", "remote"])["imported"], 1);
    assert_eq!(c.state(&second), "skipped");
    assert!(String::from_utf8_lossy(&c.hook(sid).stdout).contains(third["id"].as_str().unwrap()));
    let at = h.ok(sid, &["history", "bob"])[1]["acknowledged_at"].clone();
    assert_eq!(c.ok(sid, &["ack", id])["acknowledged_at"], at);

    // The worker starts before ACK, then a refusal puts the job back in
    // pending while the client still lacks the host's confirmation.
    let fourth = h.ok(sid, &["send", "bob", "in flight"]);
    let id = fourth["id"].as_str().unwrap();
    c.ok(sid, &["sync", "remote"]);
    link.db
        .execute(
            "UPDATE messages SET state='sending',due=unixepoch()+300 WHERE uuid=?",
            [id],
        )
        .unwrap();
    link.interrupt("drop-response");
    c.reject(sid, &["ack", id]);
    link.db
        .execute(
            "UPDATE messages SET state='pending',due=0 WHERE uuid=?",
            [id],
        )
        .unwrap();
    link.reconnect();
    c.ok(sid, &["ack", id]);
    assert_eq!(h.state(&fourth), "rejected");
    assert_eq!(c.state(&fourth), "rejected");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opening_again_after_a_lost_automatic_ack_recovers_the_body_and_first_time() {
    let (h, c, server) = pair();
    let sid = "agy:one";
    let link = InterruptedLink::new(&c, &server).await;
    let sent = h.ok(sid, &["send", "bob", "open once"]);
    let id = sent["id"].as_str().unwrap();
    assert_eq!(c.ok(sid, &["sync", "remote"])["imported"], 1);
    link.interrupt("drop-ack");
    let lost = c.command(sid).args(["inbox", "--id", id]).output().unwrap();
    assert!(!lost.status.success());
    assert!(String::from_utf8_lossy(&lost.stderr).contains(&format!("inbox --id {id}")));
    let original = h.ok(sid, &["history", "bob"]);
    assert!(original[0]["acknowledged_at"].is_i64());
    assert_eq!(original[0]["state"], "skipped");
    link.reconnect();
    assert_eq!(c.ok(sid, &["inbox", "--id", id]), original);
    assert_eq!(c.state(&sent), "skipped");
    assert_eq!(
        serde_json::from_slice::<Value>(&c.hook(sid).stdout).unwrap(),
        json!({})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ambiguous_replies_expose_a_hold_or_commit_the_original_ack_and_reply_together() {
    let (h, c, server) = pair();
    let sid = "agy:one";
    let link = InterruptedLink::new(&c, &server).await;
    let blocked = h.ok(sid, &["send", "bob", "unresolved"]);
    let id = blocked["id"].as_str().unwrap();
    c.ok(sid, &["sync", "remote"]);
    link.interrupt("drop-request");
    c.reject(sid, &["reply", id, "never stored"]);
    link.reconnect();
    c.ok(sid, &["sync", "remote"]);
    assert_eq!(
        c.ok(sid, &["inbox", "--latest", "--limit", "1"])["items"][0]["ack_pending"],
        true
    );
    let history = h.ok(sid, &["history", "bob"]);
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert!(history[0]["acknowledged_at"].is_null());
    assert!(history[0].get("ack_pending").is_none());
    c.ok(sid, &["inbox", "--id", id]);
    assert!(c.ok(sid, &["inbox"])[0].get("ack_pending").is_none());
    assert_eq!(h.state(&blocked), "skipped");

    // The reply and ACK committed together. A lost response must not
    // require a second reply. A departure preserves the worker's refusal.
    let last = h.ok(sid, &["send", "bob", "leaving"]);
    let id = last["id"].as_str().unwrap();
    c.ok(sid, &["sync", "remote"]);
    link.db
        .execute(
            "UPDATE messages SET state='sending',due=unixepoch()+300 WHERE uuid=?",
            [id],
        )
        .unwrap();
    link.interrupt("drop-response");
    let lost = c
        .command(sid)
        .args(["reply", id, "exactly once"])
        .output()
        .unwrap();
    assert!(!lost.status.success());
    assert!(String::from_utf8_lossy(&lost.stderr).contains("Check history"));
    link.reconnect();
    let history = h.ok(sid, &["history", "bob"]);
    assert_eq!(history.as_array().unwrap().len(), 3);
    assert!(history[1]["acknowledged_at"].is_i64());
    assert_eq!(history[2]["reply_to"], id);
    link.db
        .execute(
            "UPDATE messages SET state='pending',due=0 WHERE uuid=?",
            [id],
        )
        .unwrap();
    c.ok(sid, &["leave"]);
    assert_eq!(h.state(&last), "rejected");
}

#[test]
fn remote_ack_skips_only_unsent_notifications_and_preserves_unreported_results() {
    let (h, c, _server) = pair();
    let sid = "agy:one";
    let send = |body| h.ok(sid, &["send", "bob", body]);
    let ack = |dm: &Value| c.ok(sid, &["ack", dm["id"].as_str().unwrap()]);
    let sync = || c.ok(sid, &["sync", "remote"])["imported"].clone();
    let hook = || serde_json::from_slice::<Value>(&c.hook(sid).stdout).unwrap();
    let first = send("read first");
    let second = send("read before sync");
    assert_eq!(sync(), 1);
    // Only the head is on this machine. The host can acknowledge either.
    let saved = ack(&second);
    assert_eq!(ack(&second), saved);
    assert_eq!(h.state(&second), "skipped");
    let first_ack = ack(&first);
    assert_eq!(h.state(&first), "skipped");
    assert_eq!(c.state(&first), "skipped");
    assert_eq!(sync(), 0);
    assert_eq!(hook(), json!({}));
    let next = send("real delivery");
    assert_eq!(sync(), 1);
    assert!(hook()["reason"].as_str().unwrap().contains("real delivery"));
    assert_eq!(h.state(&next), "pending");
    assert_eq!(c.state(&next), "unknown");
    let next_ack = ack(&next);
    assert_eq!(h.state(&next), "unknown");
    assert_eq!(sync(), 0);
    let history = h.ok(sid, &["history", "bob"]);
    assert_eq!(history.as_array().unwrap().len(), 3);
    for (row, result) in history
        .as_array()
        .unwrap()
        .iter()
        .zip([first_ack, saved, next_ack])
    {
        assert_eq!(row["id"], result["id"]);
        assert!(result["acknowledged_at"].is_i64());
        assert_eq!(row["acknowledged_at"], result["acknowledged_at"]);
    }
    let inbox = c.ok(sid, &["inbox", "--limit", "3"]);
    for (i, row) in history.as_array().unwrap().iter().enumerate() {
        assert_eq!(inbox["items"][i]["id"], row["id"]);
        assert_eq!(inbox["items"][i]["acknowledged_at"], row["acknowledged_at"]);
    }
    c.ok(sid, &["leave"]);
    c.ok(sid, &["join", "remote", "--as", "bob"]);
    c.reject(sid, &["ack", first["id"].as_str().unwrap()]);
}

#[test]
fn remote_ack_distinguishes_preparation_from_an_in_flight_notification() {
    let (h, c, _server) = pair();
    let sid = "agy:one";
    let sync = || c.ok(sid, &["sync", "remote"])["imported"].clone();
    for state in ["preparing", "submitted", "sending", "rejected"] {
        let dm = h.ok(sid, &["send", "bob", state]);
        let id = dm["id"].as_str().unwrap();
        assert_eq!(sync(), 1);
        c.db().execute(
            "UPDATE messages SET state=CASE ?1 WHEN 'submitted' THEN 'submitted' ELSE 'sending' END,
             preparation=CASE ?1 WHEN 'preparing' THEN 'token' END, due=unixepoch()+300 WHERE uuid=?2",
            [state,id],
        ).unwrap();
        let result = c.ok(sid, &["ack", id]);
        let expected = match state {
            "preparing" => "skipped",
            "submitted" => "submitted",
            _ => {
                assert_eq!(c.state(&dm), "sending");
                assert_eq!(h.state(&dm), "pending");
                let final_state = if state == "rejected" {
                    "rejected"
                } else {
                    "submitted"
                };
                c.db()
                    .execute(
                        "UPDATE messages SET state=? WHERE uuid=?",
                        [final_state, id],
                    )
                    .unwrap();
                final_state
            }
        };
        assert_eq!(sync(), 0);
        assert_eq!(h.state(&dm), expected);
        assert_eq!(c.state(&dm), expected);
        assert_eq!(c.ok(sid, &["ack", id]), result);
        assert_eq!(h.state(&dm), expected);
    }
}

#[test]
fn durable_import_uses_host_ids_and_does_not_redeliver_after_receipt_loss() {
    let (h, c, _server) = pair();
    let sid = "agy:one";
    let sent = h.ok(sid, &["send", "bob", "offline"]);
    let id = sent["id"].as_str().unwrap().to_owned();
    assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
    // Only the originating machine owns this session despite identical IDs.
    assert_eq!(h.ok(sid, &["inbox", "--id", &id]), json!([]));
    assert_eq!(c.ok(sid, &["sync", "remote"])["imported"], 1);
    assert_eq!(c.ok(sid, &["sync", "remote"])["imported"], 0);
    let delivery = c.hook(sid);
    let result: Value = serde_json::from_slice(&delivery.stdout).unwrap();
    assert_eq!(result["decision"], "continue");
    let reason = result["reason"].as_str().unwrap();
    assert!(reason.contains(&format!("inbox --id {id}")) && reason.contains("reply"));
    let preview: Value = serde_json::from_str(reason.split_once('\n').unwrap().1).unwrap();
    assert_eq!(preview["preview"], "offline");
    assert_eq!(preview["truncated"], false);
    assert!(preview.get("body").is_none());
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
    assert_eq!(call("/v1/link", json!({"op":"connect"})).0, 404);
    assert_eq!(call("/v1/manual", json!({"action":"list"})).0, 404);
    assert_eq!(call("/v2/link", json!({"op":"connect"})).0, 401);
    assert_eq!(
        call("/v2/manual", json!({"action":"list"})).1,
        json!([{"name":"work","members":2}])
    );
    assert_eq!(
        call(
            "/v2/manual",
            json!({"action":"join","name":"private","alias":"eve"})
        )
        .0,
        400
    );
    assert_eq!(
        call(
            "/v2/manual",
            json!({"action":"join","name":"work","alias":"bot"})
        )
        .0,
        200
    );
    let sent = c.ok(sid, &["send", "bot", "manual check"]);
    assert_eq!(sent["state"], "manual");
    let req = |args: Value| json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"consortium","_meta":{"threadId":"one"},"arguments":args}});
    for id in [
        json!(2),
        json!("2"),
        json!("018f5097-4311-7a50-8965-2188013a8b21"),
    ] {
        assert_eq!(call("/v2/manual", json!({"action":"inbox","id":id})).0, 400);
        assert_eq!(call("/v2/manual", json!({"action":"ack","id":id})).0, 400);
        assert_eq!(
            call("/mcp", req(json!({"action":"reply","id":id,"body":"bad"}))).1["result"]["isError"],
            true
        );
    }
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
            "/v2/manual",
            json!({"action":"reply","id":sent["id"],"body":"reply"})
        )
        .0,
        200
    );
    assert_eq!(c.ok(sid, &["history", "bot"])[1]["body"], "reply");
    let opened = serde_json::from_str::<Value>(text).unwrap();
    assert!(opened[0]["acknowledged_at"].is_i64());
    assert_eq!(
        opened[0]["acknowledged_at"],
        c.ok(sid, &["history", "bot"])[0]["acknowledged_at"]
    );
    let args = json!({"action":"ack","id":sent["id"],"acknowledged_at":123});
    let (status, ack) = call("/v2/manual", args.clone());
    assert_eq!(status, 200);
    assert!(ack["acknowledged_at"].as_i64().unwrap() > 123);
    let (_, repeated) = call("/mcp", req(args));
    assert_eq!(
        serde_json::from_str::<Value>(repeated["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap(),
        ack
    );
    let history = c.ok(sid, &["history", "bot"]);
    assert_eq!(history[0]["state"], "manual");
    assert_eq!(history[0]["acknowledged_at"], ack["acknowledged_at"]);
    assert_eq!(history.as_array().unwrap().len(), 2);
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
