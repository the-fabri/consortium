//! Public API contracts exercised by an independent HTTP client.
use super::{Device, Server, pair};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader},
    process::Command,
    time::{Duration, Instant},
};

const WATCH: &str = "/v2/observe";
const PARTICIPATE: &str = "/v2/participate";
const ACTOR: &str = "agy:one";

struct Client {
    url: String,
    key: String,
    grant: String,
}

impl Client {
    fn new(host: &Device, server: &Server, room: &str, flags: &[&str]) -> Self {
        let file = host.0.path().join(uuid::Uuid::new_v4().to_string());
        let mut args = vec!["share", room, "--out", file.to_str().unwrap()];
        args.extend(flags);
        let share = host.ok(ACTOR, &args);
        let key = fs::read_to_string(file).unwrap().trim().to_owned();
        assert!(!share.to_string().contains(&key));
        Self {
            url: server.1.clone(),
            key,
            grant: share["id"].to_string(),
        }
    }

    fn post(&self, path: &str, body: Value) -> ureq::http::Response<ureq::Body> {
        ureq::post(format!("{}{path}", self.url))
            .config()
            .http_status_as_error(false)
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .header("Authorization", format!("Bearer {}", self.key))
            .send_json(body)
            .unwrap()
    }

    fn call(&self, path: &str, body: Value) -> Value {
        let mut r = self.post(path, body);
        assert_eq!(r.status(), 200, "{:?}", r.body_mut().read_to_string());
        r.body_mut().read_json().unwrap()
    }

    fn stream(&self, after: &Value) -> Events {
        let r = self.post(WATCH, json!({"action":"stream","after":after}));
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["content-type"], "text/event-stream");
        assert_eq!(r.headers()["cache-control"], "no-store");
        Events(BufReader::new(r.into_body().into_reader()))
    }
}

struct Events(BufReader<ureq::BodyReader<'static>>);
impl Events {
    fn read(&mut self, expected: &str) -> Value {
        let mut name = String::new();
        let mut data = None;
        let mut cursor = None;
        for line in (&mut self.0).lines() {
            let line = line.unwrap();
            if line.is_empty() && data.is_some() {
                break;
            }
            if let Some((key, value)) = line.split_once(':') {
                match key {
                    "event" => name = value.trim().into(),
                    "data" => data = Some(serde_json::from_str::<Value>(value).unwrap()),
                    "id" => cursor = Some(value.trim().to_owned()),
                    _ => (),
                }
            }
        }
        assert_eq!(name, expected);
        let data = data.unwrap();
        if matches!(expected, "observers.changed" | "server.version") {
            assert!(cursor.is_none());
        } else {
            let cursor = cursor.unwrap();
            if let Some(id) = data.get("cursor") {
                assert_eq!(id, &cursor);
            }
            assert_ne!(data["id"], cursor);
        }
        data
    }

    fn ended(&mut self) {
        assert!(self.0.fill_buf().unwrap().is_empty());
    }
}

#[test]
fn version_settings_belong_to_the_host_and_the_lifetime_of_a_local_room() {
    let (host, client, _server) = pair();
    host.reject(ACTOR, &["settings", "--share-version", "inherit"]);
    host.reject(ACTOR, &["settings", "missing", "--share-version", "on"]);
    client.reject(ACTOR, &["settings", "remote", "--share-version", "on"]);
    assert_eq!(host.ok(ACTOR, &["settings"])["share_version"], false);
    host.ok(ACTOR, &["settings", "private", "--share-version", "on"]);
    assert_eq!(
        host.ok(ACTOR, &["settings", "private"]),
        json!({"name":"private","share_version":true,"source":"consortium"})
    );
    host.ok(ACTOR, &["delete", "private", "--confirm"]);
    host.ok(ACTOR, &["create", "private"]);
    assert_eq!(
        host.ok(ACTOR, &["settings", "private"]),
        json!({"name":"private","share_version":false,"source":"host"})
    );
}

#[test]
fn version_visibility_follows_the_effective_policy_on_live_and_resumed_streams() {
    let (host, _, server) = pair();
    let watcher = Client::new(&host, &server, "work", &["--observer", "--participate"]);
    let private = Client::new(&host, &server, "private", &["--observer"]);
    let mut live = watcher.stream(&Value::Null);
    let snap = live.read("snapshot");
    let refresh = || {
        watcher.call(
            WATCH,
            json!({"action":"snapshot","connection":snap["connection"]}),
        )
    };
    assert!(snap.get("server_version").is_none());
    assert!(refresh().get("server_version").is_none());
    let version = env!("CARGO_PKG_VERSION");
    host.ok(ACTOR, &["settings", "private", "--share-version", "off"]);
    host.ok(ACTOR, &["settings", "--share-version", "on"]);
    assert_eq!(
        live.read("server.version"),
        json!({"server_version":version})
    );
    assert_eq!(refresh()["server_version"], version);
    let history = watcher.call(
        WATCH,
        json!({"action":"history","connection":snap["connection"]}),
    );
    assert!(history.get("server_version").is_none());
    let identity = watcher.call(PARTICIPATE, json!({"action":"whoami"}));
    assert!(identity.get("server_version").is_none());
    assert_eq!(host.ok(ACTOR, &["settings", "work"])["source"], "host");
    let mut private_stream = private.stream(&Value::Null);
    let private_snap = private_stream.read("snapshot");
    assert!(private_snap.get("server_version").is_none());
    // The viewer cannot change the policy, even with a participation grant.
    assert_eq!(
        watcher
            .post(WATCH, json!({"action":"settings","share_version":false}))
            .status(),
        400
    );
    assert_eq!(
        watcher
            .post(
                "/mcp",
                json!({"jsonrpc":"2.0","id":1,"method":"initialize"})
            )
            .status(),
        401
    );
    host.ok(ACTOR, &["settings", "work", "--share-version", "off"]);
    assert_eq!(live.read("server.version"), json!({}));
    assert!(refresh().get("server_version").is_none());
    assert_eq!(refresh()["cursor"], snap["cursor"]);
    let mut hidden = watcher.stream(&snap["cursor"]);
    assert!(hidden.read("ready").get("server_version").is_none());
    host.ok(
        ACTOR,
        &["settings", "private", "--share-version", "inherit"],
    );
    assert_eq!(
        private_stream.read("server.version")["server_version"],
        version
    );
    let mut resumed = private.stream(&private_snap["cursor"]);
    assert_eq!(resumed.read("ready")["server_version"], version);
    host.ok(ACTOR, &["settings", "--share-version", "off"]);
    assert_eq!(resumed.read("server.version"), json!({}));
    host.ok(ACTOR, &["settings", "work", "--share-version", "on"]);
    assert_eq!(
        watcher.stream(&Value::Null).read("snapshot")["server_version"],
        version
    );
}

fn wait_count(host: &Device, n: i64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let roster = host.ok(ACTOR, &["members", "--observers"]);
        if roster["observer_count"] == n {
            break;
        }
        assert!(Instant::now() < deadline, "{roster}");
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[cfg(unix)]
#[test]
fn graceful_shutdown_releases_only_this_servers_streams_before_exit() {
    let (host, _, mut first) = pair();
    let second = host.server();
    let mut viewer = Client::new(&host, &first, "work", &["--observer"]);
    let mut stream = viewer.stream(&Value::Null);
    stream.read("snapshot");
    viewer.url.clone_from(&second.1);
    let mut survivor = viewer.stream(&Value::Null);
    assert_eq!(survivor.read("snapshot")["observer_count"], 2);
    assert_eq!(stream.read("observers.changed")["observer_count"], 2);
    let interrupted = Command::new("kill")
        .args(["-INT", &first.0.id().to_string()])
        .status()
        .unwrap();
    assert!(interrupted.success());
    let deadline = Instant::now() + Duration::from_secs(5);
    while first.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "open stream blocked shutdown");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(first.0.wait().unwrap().success());
    assert_eq!(
        host.ok(ACTOR, &["members", "--observers"])["observer_count"],
        1
    );
    stream.ended();
    assert_eq!(survivor.read("observers.changed")["observer_count"], 1);
}

#[test]
fn roster_keeps_observers_out_of_mcp_targets_and_expires_lost_connections() {
    let (host, _, server) = pair();
    let mcp = Client::new(&host, &server, "work", &["--manual"]);
    let watch = Client::new(&host, &server, "work", &["--observer", "--label", "Audit"]);
    let mut stream = watch.stream(&Value::Null);
    let snap = stream.read("snapshot");
    let call = |args: Value| {
        let r = mcp.call(
            "/mcp",
            json!({"jsonrpc":"2.0","method":"tools/call","id":1,
            "params":{"name":"consortium","arguments":args}}),
        );
        r["result"].clone()
    };
    assert_eq!(
        call(json!({"action":"join","name":"work","alias":"agent"}))["isError"],
        false
    );
    let summary = call(json!({"action":"members"}));
    let block = |v: &Value, i: usize| {
        serde_json::from_str::<Value>(v["content"][i]["text"].as_str().unwrap()).unwrap()
    };
    let members = host.ok(ACTOR, &["members"]);
    assert_eq!(block(&summary, 0), members);
    assert_eq!(block(&summary, 1), json!({"observer_count":1}));
    assert!(!summary.to_string().contains("Audit"));
    let single = call(json!({"action":"members","include_observers":false}));
    assert_eq!(single["content"].as_array().unwrap().len(), 1);
    assert_eq!(
        block(&single, 0),
        json!({"members":members, "observer_count":1})
    );
    let details = call(json!({"action":"members","include_observers":true}));
    assert_eq!(
        block(&details, 0),
        host.ok(ACTOR, &["members", "--observers"])
    );
    assert_eq!(block(&details, 0)["observers"][0]["label"], "Audit");
    assert_eq!(
        call(json!({"action":"members","include_observers":"true"}))["isError"],
        true
    );
    assert_eq!(
        call(json!({"action":"send","alias":"Audit","body":"test"}))["isError"],
        true
    );
    assert_eq!(mcp.call("/v2/manual", json!({"action":"members"})), members);
    assert_eq!(stream.read("member.joined")["alias"], "agent");
    let view = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_cstm"))
            .env("CSTM_HOME", host.0.path().join("state"))
            .args(["--session", ACTOR, "members"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(view(&[]).contains("Observers  1"));
    assert!(!view(&[]).contains("Audit"));
    assert!(view(&["--observers"]).contains("Audit"));
    host.db()
        .execute("UPDATE observer_connections SET expires=unixepoch()", [])
        .unwrap();
    wait_count(&host, 0);
    stream.ended();
    assert_eq!(
        watch
            .post(
                WATCH,
                json!({"action":"history","connection":snap["connection"]})
            )
            .status(),
        400
    );
}

#[test]
fn snapshot_pages_and_replay_cover_changes_between_connections_in_host_order() {
    let (host, client, server) = pair();
    let watcher = Client::new(&host, &server, "work", &["--observer"]);
    let private = Client::new(&host, &server, "private", &["--observer"]);
    let mut private_stream = private.stream(&Value::Null);
    let empty = private_stream.read("snapshot");
    assert!(empty["through"].is_null());
    let mut events = watcher.stream(&empty["cursor"]);
    let snap = events.read("snapshot");
    assert_eq!(snap["reset"], true);
    let conn = &snap["connection"];
    let first = watcher.call(
        WATCH,
        json!({"action":"history","connection":conn,"limit":1,"through":snap["through"]}),
    );
    assert_eq!(first["items"][0]["alias"], "alice");
    assert_eq!(first["next"], first["items"][0]["id"]);
    let sent = client.ok(ACTOR, &["send", "alice", "created during pagination"]);
    let next = watcher.call(
        WATCH,
        json!({"action":"history","connection":conn,"after":first["next"],"through":first["through"]})
    );
    assert_eq!(next["items"].as_array().unwrap().len(), 1);
    assert_eq!(next["items"][0]["alias"], "bob");
    assert!(next["next"].is_null());
    assert_eq!(
        private
            .post(
                WATCH,
                json!({"action":"history","connection":empty["connection"],"through":sent["id"]})
            )
            .status(),
        400
    );
    drop(events);
    wait_count(&host, 0);
    assert_eq!(
        watcher
            .post(WATCH, json!({"action":"history","connection":conn}))
            .status(),
        400
    );

    let id = sent["id"].as_str().unwrap();
    let ack = host.ok(ACTOR, &["ack", id]);
    assert_eq!(host.ok(ACTOR, &["ack", id]), ack);
    host.ok(ACTOR, &["rename", "new-alice"]);
    host.ok(ACTOR, &["leave"]);
    host.ok(ACTOR, &["join", "work", "--as", "alice"]);

    let mut replay = watcher.stream(&snap["cursor"]);
    let ready = replay.read("ready");
    assert_ne!(ready["connection"], *conn);
    let original = replay.read("message.created");
    assert_eq!(original["id"], id);
    assert_eq!(original["state"], "pending");
    assert!(original["acknowledged_at"].is_null());
    assert_eq!(replay.read("message.acknowledged"), ack);
    assert_eq!(
        replay.read("message.delivery_changed"),
        json!({"id":id,"to_id":original["to_id"],"previous_state":"pending","state":"skipped"})
    );
    let rename = replay.read("member.renamed");
    assert_eq!(rename["previous_alias"], "alice");
    assert_eq!(rename["alias"], "new-alice");
    assert_eq!(rename["member_id"], original["to_id"]);
    assert_eq!(replay.read("member.left")["member_id"], original["to_id"]);
    let replacement = replay.read("member.joined");
    assert_ne!(replacement["member_id"], original["to_id"]);
    let page = watcher.call(
        WATCH,
        json!({"action":"history","connection":ready["connection"]}),
    );
    assert_eq!(page["items"][2]["to"], "alice");
    assert_eq!(page["items"][2]["to_id"], original["to_id"]);
    assert_eq!(page["items"][2]["acknowledged_at"], ack["acknowledged_at"]);
    assert_eq!(page["items"][2]["state"], "skipped");
    assert_eq!(page["items"][5], replacement);
    host.ok(ACTOR, &["unshare", "work"]);
    replay.ended();
    let untouched = private.call(
        WATCH,
        json!({"action":"snapshot","connection":empty["connection"]}),
    );
    assert_eq!(untouched, empty);
}

#[test]
fn presence_is_visible_across_machines_but_does_not_deliver_or_authorize() {
    let (host, remote, server) = pair();
    let watch = Client::new(
        &host,
        &server,
        "work",
        &["--observer", "--label", "Desk Viewer"],
    );
    let other = Client::new(&host, &server, "work", &["--observer"]);
    let human = Client::new(&host, &server, "work", &["--participate"]);
    let manual = Client::new(&host, &server, "work", &["--manual"]);
    let private = Client::new(&host, &server, "private", &["--observer"]);
    for path in ["/v2/link", "/v2/manual", PARTICIPATE, "/mcp"] {
        assert_eq!(
            watch
                .post(
                    path,
                    json!({"jsonrpc":"2.0","method":"tools/list","action":"join","alias":"bad"})
                )
                .status(),
            401
        );
    }
    for c in [&human, &manual] {
        assert_eq!(c.post(WATCH, json!({"action":"stream"})).status(), 401);
    }
    let dm = remote.ok(ACTOR, &["send", "alice", "before"]);
    let inbox = host.ok(ACTOR, &["inbox"]);
    wait_count(&host, 0);
    let mut events = watch.stream(&Value::Null);
    let snap = events.read("snapshot");
    assert_eq!(snap["observer_count"], 1);
    assert_eq!(snap["can_participate"], false);
    assert_eq!(snap["members"].as_array().unwrap().len(), 2);
    assert_eq!(snap["members"][0]["pending_dms"], 1);
    assert_eq!(snap["members"][0]["sending_dms"], 0);
    assert!(!snap.to_string().contains(ACTOR));
    let connection = &snap["connection"];
    let request = json!({"action":"history","connection":connection,"through":dm["id"]});
    for c in [&private, &other] {
        assert_eq!(c.post(WATCH, request.clone()).status(), 400);
    }
    for action in ["send", "ack", "inbox", "reply", "join", "leave", "remove"] {
        assert_eq!(
            watch
                .post(
                    WATCH,
                    json!({"action":action,"connection":connection,"id":dm["id"]})
                )
                .status(),
            400
        );
    }
    let roster = remote.ok(ACTOR, &["members", "--observers"]);
    assert_eq!(roster, host.ok(ACTOR, &["members", "--observers"]));
    assert_eq!(roster["observer_count"], 1);
    assert_eq!(roster["observers"][0]["label"], "Desk Viewer");
    assert_eq!(roster["members"], host.ok(ACTOR, &["members"]));
    assert!(!roster.to_string().contains(connection.as_str().unwrap()));
    let mut other_stream = other.stream(&Value::Null);
    assert_eq!(other_stream.read("snapshot")["observer_count"], 2);
    assert_eq!(events.read("observers.changed")["observer_count"], 2);
    drop(other_stream);
    wait_count(&host, 1);
    assert_eq!(events.read("observers.changed")["observer_count"], 1);
    let history = watch.call(WATCH, request.clone());
    assert_eq!(history["items"][2]["body"], "before");
    assert!(history["items"][2]["acknowledged_at"].is_null());
    assert_eq!(host.ok(ACTOR, &["inbox"]), inbox);
    assert_eq!(host.state(&dm), "pending");
    host.ok(ACTOR, &["revoke", "work", &watch.grant]);
    events.ended();
    assert_eq!(watch.post(WATCH, request).status(), 401);
    wait_count(&host, 0);
    assert_eq!(host.ok(ACTOR, &["inbox"]), inbox);
}

#[test]
fn old_cursor_resets_without_losing_history_after_overflow_or_revocation() {
    let (host, client, server) = pair();
    let watcher = Client::new(&host, &server, "work", &["--observer"]);
    let dm = client.ok(ACTOR, &["send", "alice", "long running delivery"]);
    let mut stream = watcher.stream(&Value::Null);
    let snap = stream.read("snapshot");
    // A single commit puts both a connected viewer and a reconnecting
    // viewer behind the window, without relying on network timing.
    let mut db = host.db();
    let tx = db.transaction().unwrap();
    {
        let mut statement = tx.prepare(
            "UPDATE messages SET state=CASE state WHEN 'pending' THEN 'sending' ELSE 'pending' END
             WHERE uuid=?"
        ).unwrap();
        for _ in 0..1026 {
            statement.execute([dm["id"].as_str().unwrap()]).unwrap();
        }
    }
    tx.commit().unwrap();
    let size = || {
        db.query_row(
            "SELECT count(*) FROM observer_changes WHERE room='work'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(size(), 1024);
    let reset = stream.read("snapshot");
    assert_eq!(reset["reset"], true);
    assert_eq!(reset["connection"], snap["connection"]);
    assert_eq!(reset["through"], dm["id"]);
    assert_ne!(reset["cursor"], snap["cursor"]);
    let mut second = watcher.stream(&snap["cursor"]);
    let resume = second.read("snapshot");
    assert_eq!(resume["reset"], true);
    assert_eq!(resume["cursor"], reset["cursor"]);
    assert_ne!(resume["connection"], reset["connection"]);
    host.ok(ACTOR, &["revoke", "work", &watcher.grant]);
    assert_eq!(size(), 0);
    let new_grant = Client::new(&host, &server, "work", &["--observer"]);
    let mut again = new_grant.stream(&reset["cursor"]);
    let fresh = again.read("snapshot");
    assert_eq!(fresh["reset"], true);
    let page = new_grant.call(
        WATCH,
        json!({"action":"history","connection":fresh["connection"]}),
    );
    assert_eq!(page["items"].as_array().unwrap().len(), 3);
    assert_eq!(page["items"][2]["id"], dm["id"]);
    assert_eq!(page["items"][2]["state"], "pending");
}

#[test]
fn participation_only_is_a_manual_inbox_and_preserves_the_recorded_role() {
    let (host, client, server) = pair();
    let person = Client::new(&host, &server, "work", &["--participate"]);
    let me = person.call(PARTICIPATE, json!({"action":"join","alias":"editor"}));
    let member = &me["member_id"];
    let dm = client.ok(ACTOR, &["send", "alice", "other members"]);
    for action in ["ack", "reply", "receipt"] {
        let request = json!({"action":action,"member_id":member,"id":dm["id"],"body":"test"});
        assert_eq!(person.post(PARTICIPATE, request).status(), 400);
    }
    assert_eq!(host.state(&dm), "pending");
    let delivered = host.ok(ACTOR, &["send", "editor", "manual DM"]);
    assert_eq!(delivered["state"], "manual");
    assert_eq!(person.post(WATCH, json!({"action":"stream"})).status(), 401);
    assert_eq!(
        host.ok(ACTOR, &["members", "--observers"])["observer_count"],
        0
    );
    host.ok(ACTOR, &["revoke", "work", &person.grant]);
    // A custom harness may use the same display name as a human.
    host.ok("human:adapter", &["join", "work", "--as", "editor"]);
    let watcher = Client::new(&host, &server, "work", &["--observer"]);
    let mut stream = watcher.stream(&Value::Null);
    let snap = stream.read("snapshot");
    assert_eq!(snap["members"][2]["kind"], "agent");
    assert_eq!(snap["members"][2]["delivery"], "automatic");
    assert_ne!(snap["members"][2]["id"], *member);
    let page = watcher.call(
        WATCH,
        json!({"action":"history","connection":snap["connection"]}),
    );
    let retired: Vec<_> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["member_id"] == *member)
        .collect();
    assert_eq!(retired.len(), 2);
    assert!(retired.iter().all(|item| item["member_kind"] == "human"));
}

#[test]
fn participation_only_can_address_a_membership_without_observing_its_messages() {
    let (host, _, server) = pair();
    let client = Client::new(&host, &server, "work", &["--participate"]);
    let joined = client.call(PARTICIPATE, json!({"action":"join","alias":"editor"}));
    let id = &joined["member_id"];
    let members = || client.call(PARTICIPATE, json!({"action":"members","member_id":id}));
    let roster = members();
    assert_eq!(roster["observer_count"], 0);
    assert!(roster.get("observers").is_none());
    let alice = &roster["members"][0];
    assert_eq!(alice["alias"], "alice");
    assert_eq!(alice["kind"], "agent");
    assert_eq!(alice.as_object().unwrap().len(), 4);
    let original = &alice["id"];
    assert!(original.is_string());
    let editor = roster["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == *id)
        .unwrap();
    assert_eq!(editor["kind"], "human");
    assert_eq!(client.post(WATCH, json!({"action":"stream"})).status(), 401);
    assert_eq!(
        client
            .post("/v2/manual", json!({"action":"members"}))
            .status(),
        401
    );
    assert_eq!(
        client
            .post(
                PARTICIPATE,
                json!({"action":"members","member_id":original})
            )
            .status(),
        400
    );
    let mut draft = json!({"action":"send","member_id":id,"alias":"alice","body":"test"});
    assert_eq!(client.post(PARTICIPATE, draft.clone()).status(), 400);
    draft["to_id"] = original.clone();
    host.ok(ACTOR, &["leave"]);
    host.ok(ACTOR, &["join", "work", "--as", "alice"]);
    assert_eq!(client.post(PARTICIPATE, draft.clone()).status(), 400);
    assert_eq!(host.ok(ACTOR, &["inbox"]), json!([]));
    draft["to_id"] = members()["members"][0]["id"].clone();
    assert_ne!(draft["to_id"], *original);
    let sent = client.call(PARTICIPATE, draft);
    assert_eq!(host.ok(ACTOR, &["inbox"])[0]["id"], sent["id"]);
}

#[test]
fn human_draft_cannot_follow_a_reused_recipient_alias() {
    let (host, _, server) = pair();
    let viewer = Client::new(&host, &server, "work", &["--observer", "--participate"]);
    let mut stream = viewer.stream(&Value::Null);
    let snap = stream.read("snapshot");
    let first = &snap["members"][0];
    assert_eq!(first["alias"], "alice");
    let editor = viewer.call(PARTICIPATE, json!({"action":"join","alias":"editor"}));
    let mut draft = json!({"action":"send","member_id":editor["member_id"],"alias":"alice",
        "to_id":first["id"],"body":"draft"});
    let original = viewer.call(PARTICIPATE, draft.clone());
    assert_eq!(original["to"], "alice");
    host.ok(ACTOR, &["leave"]);
    host.ok(ACTOR, &["join", "work", "--as", "alice"]);
    assert_eq!(viewer.post(PARTICIPATE, draft.clone()).status(), 400);
    assert_eq!(host.ok(ACTOR, &["inbox"]), json!([]));
    let fresh = viewer.call(
        WATCH,
        json!({"action":"snapshot", "connection":snap["connection"]}),
    );
    draft["to_id"] = fresh["members"][0]["id"].clone();
    let selected = viewer.call(PARTICIPATE, draft);
    assert_eq!(host.ok(ACTOR, &["inbox"])[0]["id"], selected["id"]);
}

#[test]
fn human_can_observe_their_own_dm_without_opening_it_and_leave_without_disconnect() {
    let (host, _, server) = pair();
    let c = Client::new(&host, &server, "work", &["--observer", "--participate"]);
    let me = || c.call(PARTICIPATE, json!({"action":"whoami"}));
    let join = || c.call(PARTICIPATE, json!({"action":"join","alias":"editor"}));
    let mut stream = c.stream(&Value::Null);
    let snap = stream.read("snapshot");
    assert_eq!(snap["can_participate"], true);
    assert!(me()["member_id"].is_null());
    assert_eq!(
        c.post(
            PARTICIPATE,
            json!({"action":"join","name":"private","alias":"editor"})
        )
        .status(),
        400
    );
    let joined = join();
    let id = &joined["member_id"];
    let event = stream.read("member.joined");
    assert_eq!(event["member_id"], *id);
    assert_eq!(event["member_kind"], "human");
    assert_eq!(event["delivery"], "manual");
    assert_eq!(me(), joined);
    drop(stream);
    wait_count(&host, 0);
    let sent = host.ok(ACTOR, &["send", "editor", "while away"]);
    assert_eq!(sent["state"], "manual");
    let mut stream = c.stream(&Value::Null);
    let snap = stream.read("snapshot");
    assert_eq!(me(), joined);
    let history = c.call(
        WATCH,
        json!({"action":"history","connection":snap["connection"],"latest":true,"limit":1}),
    );
    assert_eq!(history["items"][0]["body"], "while away");
    let inbox = c.call(
        PARTICIPATE,
        json!({"action":"inbox","limit":1,"member_id":id}),
    );
    assert_eq!(inbox["items"][0]["preview"], "while away");
    assert!(inbox["items"][0].get("body").is_none());
    let receipt = || host.ok(ACTOR, &["receipt", sent["id"].as_str().unwrap()]);
    assert!(receipt()["acknowledged_at"].is_null());
    let open = json!({"action":"inbox","member_id":id,"id":sent["id"]});
    let item = c.call(PARTICIPATE, open.clone());
    let ack = stream.read("message.acknowledged");
    assert_eq!(ack["acknowledged_at"], item[0]["acknowledged_at"]);
    assert_eq!(receipt()["acknowledged_at"], ack["acknowledged_at"]);
    assert_eq!(c.call(PARTICIPATE, open.clone()), item);
    let reply = json!({"action":"reply","member_id":id,"id":sent["id"],"body":"reviewed"});
    let answer = c.call(PARTICIPATE, reply.clone());
    let dm = stream.read("message.created");
    assert_eq!(dm["id"], answer["id"]);
    assert_eq!(dm["from_id"], *id);
    assert_eq!(dm["reply_to"], sent["id"]);
    let leave = json!({"action":"leave","member_id":id});
    c.call(PARTICIPATE, leave.clone());
    assert_eq!(stream.read("member.left")["member_id"], *id);
    let new = join();
    assert_ne!(new["member_id"], *id);
    for stale in [open, reply, leave] {
        assert_eq!(c.post(PARTICIPATE, stale).status(), 400);
    }
    assert_eq!(
        c.call(
            PARTICIPATE,
            json!({"action":"inbox","member_id":new["member_id"],"id":sent["id"]})
        ),
        json!([])
    );
    assert_eq!(
        c.post(
            PARTICIPATE,
            json!({"action":"ack","member_id":new["member_id"],"id":sent["id"]})
        )
        .status(),
        400
    );
    let history = c.call(
        WATCH,
        json!({"action":"history","connection":snap["connection"]}),
    );
    assert!(
        history["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["to_id"] == *id)
    );
    host.ok(ACTOR, &["revoke", "work", &c.grant]);
    assert_eq!(host.ok(ACTOR, &["members"]).as_array().unwrap().len(), 2);
    assert_eq!(
        c.post(PARTICIPATE, json!({"action":"whoami"})).status(),
        401
    );
}
