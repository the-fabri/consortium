"""Run on POSIX after cargo build. No vendor login, tunnel or browser required."""

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.request import ProxyHandler, Request, build_opener

ROOT = Path(__file__).resolve().parents[1]
CONNECTORS = ROOT / "connectors"
BIN = ROOT / "target" / "debug" / "cstm"


def cli(*args):
    output = subprocess.check_output([BIN, "--json-output", *args], timeout=10)
    return json.loads(output)


def credential(name):
    path = Path(os.environ["CSTM_HOME"]) / name
    grant = cli("share", "demo", "--manual", "--out", path)
    assert path.read_text().strip() not in json.dumps(grant)
    return path, grant["id"]


def rpc(method, params):
    return {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}


def tool(**args):
    return rpc("tools/call", {"name": "consortium", "arguments": args})


def read_result(response):
    result = response["result"]
    assert not result["isError"], result
    return json.loads(result["content"][0]["text"])


def adapter_check(api):
    """Use the original delivery protocol with a bound MCP session on the client."""

    def bound(sid, req):
        data = subprocess.check_output(
            [BIN, "mcp", "--bind", "example:" + sid],
            input=json.dumps(req) + "\n",
            text=True,
            timeout=10,
        )
        return json.loads(data)

    schema = bound("one", rpc("tools/list", {}))["result"]["tools"][0]["inputSchema"]
    actions = schema["properties"]["action"]["enum"]
    assert "events" in actions and "create" not in actions
    assert {"ack", "receipt"} <= set(actions)
    for sid in ("one", "two"):
        read_result(bound(sid, tool(action="join", name="lab", alias="worker-" + sid)))
    message = api(
        action="send", alias="worker-two", body="wake only two" + "가" * 120 + "suffix"
    )
    assert cli("sync", "lab")["imported"] == 1
    program = Path(os.environ["CSTM_HOME"]) / "example"
    program.write_text(
        """#!/usr/bin/env python3
import json, pathlib, sys
req = json.load(sys.stdin)
with pathlib.Path(__file__).with_suffix(".log").open("a") as log:
    print(json.dumps(req), file=log)
print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": {"status": "submitted"}}))
"""
    )
    program.chmod(0o700)
    with subprocess.Popen([BIN, "adapter", "example", program]) as worker:
        try:
            until = time.monotonic() + 10
            while time.monotonic() < until:
                assert worker.poll() is None
                cli("sync", "lab")
                if (
                    api(action="history", alias="worker-two")[-1]["state"]
                    == "submitted"
                ):
                    break
                time.sleep(0.05)
            else:
                raise AssertionError("missing adapter receipt")
        finally:
            worker.terminate()
    (line,) = program.with_suffix(".log").read_text().splitlines()
    delivery = json.loads(line)
    assert delivery["id"] == message["id"] and delivery["method"] == "deliver"
    assert delivery["params"]["session"] == "two"
    prompt = delivery["params"]["text"]
    assert "wake only two" in prompt and "suffix" not in prompt
    preview = json.loads(prompt.split("\n", 1)[1])
    assert preview["truncated"] and "body" not in preview
    assert api(action="history", alias="worker-two")[0]["acknowledged_at"] is None
    reply = tool(action="reply", id=message["id"], body="got it")
    assert bound("one", reply)["result"]["isError"]
    ack = tool(action="ack", id=message["id"])
    assert bound("one", ack)["result"]["isError"]
    first = read_result(bound("two", ack))
    assert read_result(bound("two", ack)) == first
    delivered = api(action="history", alias="worker-two")[-1]
    assert delivered["state"] == "submitted"
    assert delivered["acknowledged_at"] == first["acknowledged_at"]
    sent = read_result(bound("two", reply))
    receipt = tool(action="receipt", id=sent["id"])
    assert bound("one", receipt)["result"]["isError"]
    assert read_result(bound("two", receipt))["acknowledged_at"] is None
    assert api(action="history", alias="worker-two")[-1]["reply_to"] == message["id"]


def check(url):
    def post(path, auth, data, *, extra=None, status=200):
        request = Request(
            url + path,
            json.dumps(data).encode(),
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
                "Authorization": auth,
                **(extra or {}),
            },
        )
        try:
            response = build_opener(ProxyHandler({})).open(request, timeout=5)
        except HTTPError as error:
            response = error
        with response:
            assert response.status == status, response.status
            body = response.read()
            return json.loads(body) if body and status == 200 else None

    # Exercise the configured transport, substituting only the server origin.
    grok, _ = credential("grok")
    sample = json.loads((CONNECTORS / "grok-bot/mcp.json").read_text())
    server = sample["mcpServers"]["consortium"]
    secret = grok.read_text().strip()
    header = server["headers"]["Authorization"].replace("${CSTM_MANUAL_KEY}", secret)
    path = server["url"].removeprefix("https://consortium.example.com")
    init = rpc(
        "initialize",
        {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"},
        },
    )
    post(path, "", init, status=401)
    post(path, header, init, extra={"Origin": "https://example.org"}, status=403)
    post(path, header, init, extra={"MCP-Protocol-Version": "invalid"}, status=400)
    assert post(path, header, init)["result"]["protocolVersion"] == "2025-11-25"
    ready = {"jsonrpc": "2.0", "method": "notifications/initialized"}
    post(path, header, ready, status=202)
    for requested in ("2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"):
        hello = rpc("initialize", dict(init["params"], protocolVersion=requested))
        agreed = post(path, header, hello)["result"]["protocolVersion"]
        assert agreed == ("2025-11-25" if requested == "2024-11-05" else requested)
        version = {"MCP-Protocol-Version": agreed}
        post(path, header, ready, extra=version, status=202)
        post(path, header, rpc("tools/list", {}), extra=version)
    tools = post(path, header, rpc("tools/list", {}))["result"]["tools"]
    schema = tools[0]["inputSchema"]["properties"]
    assert "session" not in schema and "create" not in schema["action"]["enum"]
    assert "event" not in schema and "events" not in schema["action"]["enum"]
    assert (
        read_result(post(path, header, tool(action="join", name="demo", alias="grok")))[
            "alias"
        ]
        == "grok"
    )

    # One separate manual grant per hosted integration.
    muse, _ = credential("muse")
    spec = json.loads((CONNECTORS / "muse/openapi.json").read_text())
    (route,) = spec["paths"]
    assert spec["components"]["securitySchemes"]["manualInbox"]["scheme"] == "bearer"
    content = spec["paths"][route]["post"]["requestBody"]["content"]
    fields = content["application/json"]["schema"]["properties"]
    assert set(fields) == set(schema)
    assert fields["action"] == schema["action"]
    assert {"ack", "receipt"} <= set(schema["action"]["enum"])
    assert fields["id"] == schema["id"]
    for key in ("limit", "after", "through", "latest", "include_observers"):
        assert fields[key] == schema[key]
    assert schema["id"]["type"] == "string" and schema["id"]["format"] == "uuid"

    def api(**args):
        return post(route, "Bearer " + muse.read_text().strip(), args)

    api(action="join", name="demo", alias="muse")
    targets = api(action="members")
    assert isinstance(targets, list)
    assert api(action="members", include_observers=False) == {
        "members": targets, "observer_count": 0
    }
    assert api(action="members", include_observers=True) == {
        "members": targets, "observer_count": 0, "observers": []
    }
    post(route, "Bearer " + muse.read_text().strip(), {"action": "events"}, status=400)
    assert post(path, header, tool(action="events"))["result"]["isError"]
    body = "한" * 119 + "🚀" + "ending"
    message = api(action="send", alias="grok", body=body)
    assert message["state"] == "manual"
    assert api(action="receipt", id=message["id"]) == {
        "id": message["id"],
        "state": "manual",
        "acknowledged_at": None,
    }
    denied = post(path, header, tool(action="receipt", id=message["id"]))
    assert denied["result"]["isError"]
    invalid = tool(action="inbox", id=message["id"], limit=1)
    assert post(path, header, invalid)["result"]["isError"]
    inbox = read_result(post(path, header, tool(action="inbox")))
    (short,) = (row for row in inbox if row["id"] == message["id"])
    assert "body" not in short and short["preview"] == body[:120] and short["truncated"]
    assert short["acknowledged_at"] is None
    assert api(action="history", alias="grok")[0]["acknowledged_at"] is None
    (item,) = read_result(post(path, header, tool(action="inbox", id=message["id"])))
    assert item["body"] == body and item["acknowledged_at"] > 0
    assert item["state"] == "manual" and "preview" not in item
    read_result(post(path, header, tool(action="reply", id=item["id"], body="review")))
    original, reply = api(action="history", alias="grok")
    assert reply["reply_to"] == item["id"] and original == item
    ack = read_result(post(path, header, tool(action="ack", id=item["id"])))
    assert (
        api(action="history", alias="grok")[0]["acknowledged_at"]
        == ack["acknowledged_at"]
    )
    assert api(action="inbox")[-1]["preview"] == "review"
    assert api(action="inbox", id=reply["id"])[0]["acknowledged_at"] > 0
    accepted = api(action="ack", id=reply["id"])
    assert accepted == api(action="ack", id=reply["id"])
    receipt = read_result(post(path, header, tool(action="receipt", id=reply["id"])))
    assert receipt == {**accepted, "state": "manual"}
    recent = api(action="history", alias="grok", limit=1, latest=True)
    assert recent["items"][0]["reply_to"] == item["id"]
    assert recent["next"] is None
    for i in range(32):
        read_result(post(path, header, tool(action="send", alias="muse", body=str(i))))
    first = api(action="history", alias="grok")
    assert len(first["items"]) == 32 and first["next"] == first["items"][-1]["id"]
    last = api(
        action="history", alias="grok", after=first["next"], through=first["through"]
    )
    assert [item["body"] for item in last["items"]] == ["30", "31"]
    assert last["next"] is None

    # Launch the private tunnel's local command only. Revoke while it is open.
    dot, grant = credential("dot")
    with subprocess.Popen(
        [CONNECTORS / "dots/consortium-stdio"],
        env={**os.environ, "CSTM_DOT_KEY_FILE": str(dot)},
        text=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    ) as child:

        def send(data):
            child.stdin.write(json.dumps(data) + "\n")
            child.stdin.flush()
            return json.loads(child.stdout.readline())

        send(init)
        assert send(rpc("tools/list", {}))["result"]["tools"] == tools
        assert (
            read_result(send(tool(action="join", name="demo", alias="dot")))["alias"]
            == "dot"
        )
        sent = api(action="send", alias="dot", body="for dot")
        row = read_result(send(tool(action="inbox")))[-1]
        assert (
            row["preview"] == "for dot" and not row["truncated"] and "body" not in row
        )
        assert row["acknowledged_at"] is None
        assert read_result(send(tool(action="ack", id=sent["id"])))["id"] == sent["id"]
        at = api(action="history", alias="dot")[-1]["acknowledged_at"]
        assert at > 0
        answer = read_result(send(tool(action="reply", id=sent["id"], body="done")))
        result = read_result(send(tool(action="receipt", id=answer["id"])))
        assert result["acknowledged_at"] is None
        cli("revoke", "demo", str(grant))
        assert api(action="receipt", id=sent["id"])["acknowledged_at"] == at
        out, err = child.communicate(json.dumps(tool(action="inbox")) + "\n", timeout=5)
        assert not out and child.returncode != 0 and "revoked" in err

    # Simulate Hermes' register_tool and handler context, not a model response.
    spec = importlib.util.spec_from_file_location(
        "consortium", CONNECTORS / "hermes/consortium/__init__.py"
    )
    plugin = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(plugin)

    class Context:
        def register_tool(self, *, name, toolset, handler, schema):
            assert name == toolset == schema["name"] == "consortium"
            assert schema["parameters"] == tools[0]["inputSchema"]
            self.handler = handler

    ctx = Context()
    profile = "primary"
    constants = SimpleNamespace(hermes_home_key=lambda: profile)
    with patch.dict(sys.modules, {"hermes_constants": constants}):
        plugin.register(ctx)
    assert "error" in json.loads(ctx.handler({"action": "whoami"}))

    def hermes(sid, **args):
        return json.loads(ctx.handler(args, session_id=sid, task_id="same"))

    for sid in ("first", "second"):
        assert hermes(sid, action="join", name="demo", alias=sid)["alias"] == sid
    assert hermes("first", action="members") == api(action="members", include_observers=False)
    assert hermes("first", action="members", include_observers=True)["observers"] == []
    hermes_body = "only\u2028for\u2029second"
    api(action="send", alias="second", body=hermes_body)
    assert not any(
        m["kind"] == "dm" for m in hermes("first", action="inbox", session="second")
    )
    profile = "alternate"
    assert "error" in hermes("second", action="inbox")
    profile = "primary"
    item = hermes("second", action="inbox")[-1]
    assert item["preview"] == hermes_body and "body" not in item
    assert "error" in hermes("first", action="ack", id=item["id"], session="second")
    opened = hermes("second", action="inbox", id=item["id"])[0]
    assert opened["body"] == hermes_body and opened["acknowledged_at"] > 0
    assert hermes("second", action="ack", id=item["id"])["id"] == item["id"]
    sent = hermes("second", action="reply", id=item["id"], body="received")
    assert hermes("second", action="receipt", id=sent["id"])["acknowledged_at"] is None
    assert "error" in hermes("first", action="receipt", id=sent["id"], session="second")
    assert api(action="history", alias="second")[-1]["body"] == "received"
    assert "error" in hermes("first", action="create", name="unauthorized")

    # The operator registers the connection. Tools join by the client-side name.
    invite = Path(os.environ["CSTM_HOME"]) / "invite"
    cli("share", "demo", "--out", invite)
    with patch.dict(os.environ, {"CSTM_HOME": str(invite.parent.parent / "client")}):
        cli("connect", "lab", "--server", url, "--invite", invite)
        assert hermes("third", action="list") == [{"name": "lab", "location": "remote"}]
        hermes("third", action="join", name="lab", alias="third")
        assert hermes("third", action="whoami")["consortium"] == "lab"
        sent = api(action="send", alias="third", body="remote manual")
        assert sent["state"] == "manual"
        assert hermes("third", action="inbox")[-1]["id"] == sent["id"]
        assert api(action="history", alias="third")[0]["acknowledged_at"] is None
        hermes("third", action="reply", id=sent["id"], body="remote reply")
        original, answer = api(action="history", alias="third")
        assert original["state"] == "manual" and original["acknowledged_at"] > 0
        assert answer["reply_to"] == sent["id"]
        assert hermes("third", action="receipt", id=answer["id"])["state"] == "manual"
        adapter_check(api)
        cli("disconnect", "lab")
    print(
        "Grok Bot HTTP, Muse API, Dots stdio, Hermes and remote delivery adapter passed"
    )


if __name__ == "__main__":
    if not BIN.is_file():
        raise SystemExit("Run cargo build --locked first")
    with (
        tempfile.TemporaryDirectory() as root,
        patch.dict(
            os.environ,
            {
                "CSTM_HOME": str(Path(root) / "state"),
                "HOME": root,
                "HERMES_HOME": str(Path(root) / "hermes"),
                "PATH": str(BIN.parent) + os.pathsep + os.environ["PATH"],
            },
        ),
    ):
        cli("create", "demo")
        with subprocess.Popen(
            [BIN, "serve", "--listen", "127.0.0.1:0", "--json-output"],
            text=True,
            stdout=subprocess.PIPE,
        ) as server:
            try:
                check(json.loads(server.stdout.readline())["listening"])
            finally:
                server.terminate()
