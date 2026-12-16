# /// script
# requires-python = ">=3.11"
# dependencies = ["websockets==15.0.1"]
# ///
"""Live, opt-in delivery probes. Run with uv run poc/probe.py codex|agy|tui|agy-tools|queue|approval|native."""

import asyncio as aio
import json
import secrets
import sys
import tempfile
import time
from contextlib import asynccontextmanager
from pathlib import Path

from websockets.asyncio.client import unix_connect
from websockets.exceptions import ConnectionClosedError

start = time.monotonic()


def log(*args):
    print(round(time.monotonic() - start, 2), *args, flush=True)


@asynccontextmanager
async def process(root, *cmd):
    proc = await aio.create_subprocess_exec(
        *cmd,
        cwd=root,
        stdin=aio.subprocess.PIPE,
        stdout=aio.subprocess.PIPE,
        stderr=aio.subprocess.DEVNULL,
    )
    try:
        yield proc
    finally:
        if proc.returncode is None:
            proc.terminate()
            try:
                await aio.wait_for(proc.wait(), 5)
            except TimeoutError:
                proc.kill()
                await proc.wait()


class Peer:
    def __init__(self, transport, acp=False):
        self.io, self.acp = transport, acp
        self.ident = 0
        self.pending = {}
        self.events = aio.Queue()
        self.permission = None
        self.reader = aio.create_task(self.listen())

    async def send(self, msg):
        if self.acp:
            self.io.stdin.write((json.dumps(dict(msg, jsonrpc="2.0")) + "\n").encode())
            await self.io.stdin.drain()
        else:
            await self.io.send(json.dumps(msg))

    async def listen(self):
        try:
            async for line in self.io.stdout if self.acp else self.io:
                msg = json.loads(line)
                if "id" not in msg:
                    await self.events.put((msg["method"], msg.get("params", {})))
                elif "method" in msg:
                    if self.permission and msg["method"] in (
                        "session/request_permission",
                        "item/commandExecution/requestApproval",
                    ):
                        await self.permission.put(msg["id"])
                        continue
                    log("declined", msg["method"])
                    await self.send(
                        dict(
                            id=msg["id"], error=dict(code=-32601, message="Unavailable")
                        )
                    )
                else:
                    fut = self.pending.pop(msg["id"])
                    if not fut.done():
                        fut.set_result(msg)
        except ConnectionClosedError as exc:
            if not exc.sent or exc.sent.code != 1000:
                raise
        finally:
            for fut in self.pending.values():
                if not fut.done():
                    fut.set_exception(ConnectionError("RPC closed"))

    async def call(self, method, **params):
        self.ident += 1
        fut = self.pending[self.ident] = aio.get_running_loop().create_future()
        await self.send(dict(id=self.ident, method=method, params=params))
        reply = await fut
        if "error" in reply:
            raise RuntimeError(method, str(reply["error"]["message"])[:250])
        return reply["result"]

    async def init(self):
        info = dict(name="consortium_probe", version="0.1")
        if self.acp:
            return await self.call(
                "initialize", clientInfo=info, protocolVersion=1, clientCapabilities={}
            )
        await self.call("initialize", clientInfo=info, capabilities={})
        await self.send(dict(method="initialized"))


def text(s):
    return [dict(type="text", text=s)]


async def agy(root):
    hooks = root / ".agents"
    hooks.mkdir()
    script = root / "hook.py"
    script.write_text("""import sys, json, pathlib
p = json.load(sys.stdin)
root = pathlib.Path(__file__).parent
with (root/'seen').open('a') as f:
    print(sys.argv[1], p.get('conversationId',p.get('session_id','unknown')), file=f)
if sys.argv[1]=='Stop' and (root/'pending').exists():
    (root/'pending').unlink()
    print(json.dumps(dict(decision='continue',reason='Reply only HOOK_OK. No tools.')))
else:
    print('{}')
""")
    config = {
        e: [dict(type="command", command=f"python3 {script} {e}")]
        for e in ("SessionStart", "PreInvocation", "Stop")
    }
    (hooks / "hooks.json").write_text(json.dumps(dict(probe=config)))
    async with process(root, "agy", "acp") as proc:
        a = Peer(proc, True)
        await a.init()
        params = dict(cwd=str(root), mcpServers=[])
        sid = (await a.call("session/new", **params))["sessionId"]
        log("ACP opened")

        def prompt(s):
            return a.call("session/prompt", sessionId=sid, prompt=text(s))

        def drain():
            out = ""
            while not a.events.empty():
                _, p = a.events.get_nowait()
                if p.get("sessionId") == sid:
                    u = p.get("update", {})
                    if u.get("sessionUpdate") == "agent_message_chunk":
                        out += u["content"].get("text", "")
            return out

        (root / "pending").touch()
        result = await prompt("No tools. Reply only READY.")
        out = drain()
        log(
            result.get("stopReason"),
            "ready",
            "READY" in out,
            "hook reply",
            "HOOK_OK" in out,
        )
        if (root / "seen").exists():
            log(
                "hook ID matches",
                [
                    (e, v == sid)
                    for e, v in (
                        line.split()
                        for line in (root / "seen").read_text().splitlines()
                    )
                ],
            )
        else:
            log("no hooks observed")
        first = aio.create_task(
            prompt(
                "No tools. Write numbers one through 120 in words, separated by commas."
            )
        )
        while not first.done():
            try:
                _, p = await aio.wait_for(a.events.get(), 0.3)
            except TimeoutError:
                continue
            if p.get("update", {}).get("sessionUpdate") == "agent_message_chunk":
                break
        token = secrets.token_hex(5)
        log("active at second prompt", not first.done())
        replies = await aio.gather(
            first, prompt("No tools. End your response with " + token)
        )
        log(
            "stops",
            [r.get("stopReason") for r in replies],
            "steer reply",
            token in drain(),
        )
        await a.call("session/close", sessionId=sid)
        await a.call("session/resume", sessionId=sid, **params)
        log(
            "resumed",
            (await prompt("No tools. Repeat the hex token from my previous message."))[
                "stopReason"
            ],
            token in drain(),
        )


async def codex(root):
    sock = root / "app.sock"
    async with process(
        root, "codex", "app-server", "--listen", "unix://" + str(sock)
    ) as proc:
        while not sock.exists():
            if proc.returncode is not None:
                raise RuntimeError("app server failed")
            await aio.sleep(0.1)
        async with (
            unix_connect(str(sock), proxy=None) as x,
            unix_connect(str(sock), proxy=None) as y,
        ):
            owner, bridge = Peer(x), Peer(y)
            await owner.init()
            await bridge.init()

            async def new():
                return (
                    await owner.call(
                        "thread/start",
                        cwd=str(root),
                        sandbox="read-only",
                        approvalPolicy="never",
                    )
                )["thread"]["id"]

            sid, other = await new(), await new()
            loaded = (await bridge.call("thread/loaded/list"))["data"]
            log("both loaded", sid != other and {sid, other} <= set(loaded))

            async def run(message, mode=""):
                token = secrets.token_hex(5)
                t = (
                    await bridge.call("turn/start", threadId=sid, input=text(message))
                )["turn"]
                log("second client started", mode or "idle")
                sent = False
                out = ""
                while True:
                    m, p = await owner.events.get()
                    if (
                        p.get("threadId") != sid
                        or p.get("turnId", p.get("turn", {}).get("id")) != t["id"]
                    ):
                        continue
                    item = p.get("item", {})
                    if m == "item/agentMessage/delta":
                        out += p["delta"]
                    if m == "item/completed" and item.get("type") == "commandExecution":
                        log(
                            "command exit",
                            item.get("exitCode"),
                            "id matched",
                            sid in item.get("aggregatedOutput", ""),
                        )
                    if m == "error":
                        log("error", p["error"]["message"][:120])
                    if m == "turn/completed":
                        log(
                            p["turn"]["status"],
                            "reply matched",
                            (token if mode else "READY") in out,
                        )
                        break
                    if not sent and (
                        (
                            mode == "tool"
                            and m == "item/started"
                            and item.get("type") == "commandExecution"
                        )
                        or (mode == "generation" and m == "item/agentMessage/delta")
                    ):
                        await bridge.call(
                            "turn/steer",
                            threadId=sid,
                            expectedTurnId=t["id"],
                            input=text("No more tools. End your reply with " + token),
                        )
                        sent = True
                        log("steer accepted", mode)

            await run("No tools. Reply only READY.")
            await run(
                "Run this shell command once: printenv CODEX_THREAD_ID; sleep 8. Then reply DONE.",
                "tool",
            )
            await run(
                "No tools. Write numbers one through 120 in words separated by commas.",
                "generation",
            )
            check = await owner.call("thread/read", threadId=other)
            log("other state", check["thread"]["status"]["type"])


async def agy_tools(root):
    async with process(root, "agy", "acp") as proc:
        a = Peer(proc, True)
        a.permission = aio.Queue()
        await a.init()

        async def new():
            return (await a.call("session/new", cwd=str(root), mcpServers=[]))[
                "sessionId"
            ]

        sid, other = await new(), await new()
        assert sid != other

        def prompt(s):
            return aio.create_task(
                a.call("session/prompt", sessionId=sid, prompt=text(s))
            )

        tasks = [
            prompt(
                "Run only the foreground command sleep 10 once. Do not retry on refusal. Then report all incoming labels in order."
            )
        ]
        labels = [secrets.token_hex(5) for _ in range(2)]
        out = ""
        sent = False
        started = False
        while not all(t.done() for t in tasks) or not a.events.empty():
            while not a.events.empty():
                _, p = a.events.get_nowait()
                u = p.get("update", {})
                kind = u.get("sessionUpdate")
                if p.get("sessionId") == other and kind in (
                    "agent_message_chunk",
                    "tool_call",
                ):
                    raise RuntimeError("unaddressed session reacted")
                if p.get("sessionId") != sid:
                    continue
                if kind == "agent_message_chunk":
                    out += u["content"].get("text", "")
                if kind in ("tool_call", "tool_call_update"):
                    log(kind, u.get("status"))
                    started |= u.get("status") == "in_progress"
            if (
                not sent
                and (started or not a.permission.empty())
                and not tasks[0].done()
            ):
                log("sending two prompts, approval pending", not a.permission.empty())
                for v in labels:
                    tasks.append(
                        prompt(
                            "No further tools. Include this label in your final answer: "
                            + v
                        )
                    )
                    await aio.sleep(0.15)
                sent = True
                if not a.permission.empty():
                    await aio.wait(tasks[1:], timeout=3)
                    log("resolved before cancellation", [t.done() for t in tasks[1:]])
            while not a.permission.empty():
                log("cancel permission")
                await a.send(
                    dict(
                        id=a.permission.get_nowait(),
                        result=dict(outcome=dict(outcome="cancelled")),
                    )
                )
            await aio.sleep(0.05)
        results = await aio.gather(*tasks, return_exceptions=True)
        log(
            "stops",
            [
                r.get("stopReason")
                if isinstance(r, dict)
                else str(r).replace(sid, "<session>")
                for r in results
            ],
        )
        log(
            "sent",
            sent,
            "positions",
            [out.find(v) for v in labels],
            "counts",
            [out.count(v) for v in labels],
        )

        if sent and all(isinstance(r, RuntimeError) for r in results[1:]):
            result = await prompt(
                "No tools. Reply only with these two labels in order: "
                + " ".join(labels)
            )
            retry = ""
            while not a.events.empty():
                _, p = a.events.get_nowait()
                u = p.get("update", {})
                if (
                    p.get("sessionId") == sid
                    and u.get("sessionUpdate") == "agent_message_chunk"
                ):
                    retry += u["content"]["text"]
            log("retry", result["stopReason"], [retry.find(v) for v in labels])


async def tui(root):
    import subprocess

    sock = root / "app.sock"
    mux = ["tmux", "-f", "/dev/null", "-S", str(root / "mux")]

    def screen():
        return subprocess.check_output([*mux, "capture-pane", "-p"], text=True)

    async with process(
        root,
        "codex",
        "--disable",
        "hooks",
        "app-server",
        "--listen",
        "unix://" + str(sock),
    ):
        while not sock.exists():
            await aio.sleep(0.1)
        async with unix_connect(str(sock), proxy=None) as ws:
            b = Peer(ws)
            await b.init()
            assert not (await b.call("thread/loaded/list"))["data"]
            marker = "TUI_" + secrets.token_hex(5)
            subprocess.run(
                [
                    *mux,
                    "new-session",
                    "-d",
                    "-x",
                    "130",
                    "-y",
                    "42",
                    "codex",
                    "--disable",
                    "hooks",
                    "--remote",
                    "unix://" + str(sock),
                    "No tools. Reply only " + marker,
                ],
                check=True,
            )
            try:
                for _ in range(60):
                    ids = (await b.call("thread/loaded/list"))["data"]
                    states = [
                        (await b.call("thread/read", threadId=i))["thread"] for i in ids
                    ]
                    targets = [
                        t
                        for t in states
                        if marker in t["preview"] and t["cwd"] == str(root)
                    ]
                    if (
                        len(targets) == 1
                        and targets[0]["status"]["type"] == "idle"
                        and screen().count(marker) >= 2
                    ):
                        sid = targets[0]["id"]
                        break
                    await aio.sleep(1)
                else:
                    log("setup incomplete", len(ids), screen()[:400])
                    return
                log("TUI ready")
                if sys.argv[1] == "queue":
                    v = secrets.token_hex(5)
                    result = subprocess.run(
                        [
                            "codex",
                            "queue",
                            "--remote",
                            "unix://" + str(sock),
                            "--thread",
                            sid,
                            "--message",
                            "No tools. Reply only " + v,
                        ],
                        cwd=root,
                        capture_output=True,
                        timeout=15,
                    )
                    log("queue exit", result.returncode, result.stderr.decode()[:160])
                    for _ in range(30):
                        await aio.sleep(1)
                        if "• " + v in screen():
                            log("queue reply visible")
                            break
                    else:
                        log("queue reply not detected", screen().count(v))
                    return
                markers = [secrets.token_hex(4) for _ in range(3)]
                t = (
                    await b.call(
                        "turn/start",
                        threadId=sid,
                        input=text(
                            "Run exactly one shell command: printenv CODEX_THREAD_ID; sleep 10; echo FINISHED. Then reply with only the incoming labels, in arrival order. First label "
                            + markers[0]
                        ),
                    )
                )["turn"]
                for _ in range(100):
                    await aio.sleep(0.4)
                    view = screen()
                    if "Running" in view and "sleep 10" in view:
                        break
                else:
                    log("did not see running command")
                    return
                log("command running")
                for v in markers[1:]:
                    await b.call(
                        "turn/steer",
                        threadId=sid,
                        expectedTurnId=t["id"],
                        input=text("Additional label " + v),
                    )
                    log("steer accepted")
                for _ in range(90):
                    await aio.sleep(1)
                    if (await b.call("thread/read", threadId=sid))["thread"]["status"][
                        "type"
                    ] == "idle":
                        break
                view = screen()
                log(
                    "visible counts",
                    [view.count(v) for v in markers],
                    "ID visible",
                    sid in view,
                )
                turns = (
                    await b.call("thread/turns/list", threadId=sid, itemsView="full")
                )["data"]
                for turn in turns:
                    if turn["id"] != t["id"]:
                        continue
                    log("turn", turn["status"])
                    for item in turn["items"]:
                        if item["type"] == "commandExecution":
                            output = item.get("aggregatedOutput") or ""
                            log(
                                "exit",
                                item.get("exitCode"),
                                "id",
                                sid in output,
                                "finished",
                                "FINISHED" in output,
                            )
                        if item["type"] == "agentMessage":
                            log(
                                "reply positions",
                                [item["text"].find(v) for v in markers],
                            )
            finally:
                subprocess.run([*mux, "kill-server"], check=False)


async def approval(root):
    sock = root / "app.sock"
    extra = None
    token = secrets.token_hex(5)
    for phase in ["new", "resume"]:
        async with process(
            root, "codex", "app-server", "--listen", "unix://" + str(sock)
        ):
            while not sock.exists():
                await aio.sleep(0.1)
            async with unix_connect(str(sock), proxy=None) as ws:
                c = Peer(ws)
                c.permission = aio.Queue()
                await c.init()
                args = dict(
                    cwd=str(root), sandbox="read-only", approvalPolicy="untrusted"
                )
                if phase == "new":
                    sid = (await c.call("thread/start", **args))["thread"]["id"]
                    msg = (
                        "Remember label "
                        + token
                        + ". Run the single command sleep 2. Do not retry on denial. Reply READY after the attempt."
                    )
                else:
                    thread = (await c.call("thread/resume", threadId=sid, **args))[
                        "thread"
                    ]
                    assert thread["id"] == sid
                    msg = "No tools. Repeat the original label from my first message."
                turn = (await c.call("turn/start", threadId=sid, input=text(msg)))[
                    "turn"
                ]
                if phase == "new":
                    try:
                        req = await aio.wait_for(c.permission.get(), 20)
                    except TimeoutError:
                        log("no approval request")
                    else:
                        extra = secrets.token_hex(5)
                        try:
                            async with aio.timeout(3):
                                await c.call(
                                    "turn/steer",
                                    threadId=sid,
                                    expectedTurnId=turn["id"],
                                    input=text(
                                        "No tools. Include " + extra + " in your reply."
                                    ),
                                )
                            log("steer accepted before decision")
                        except (RuntimeError, TimeoutError) as err:
                            log("steer unresolved or rejected", type(err).__name__)
                        finally:
                            await c.send(dict(id=req, result=dict(decision="decline")))
                            log("declined test request")
                out = ""
                while True:
                    method, p = await c.events.get()
                    if method == "item/agentMessage/delta":
                        out += p["delta"]
                    if method == "turn/completed" and p["turn"]["id"] == turn["id"]:
                        log(
                            phase,
                            p["turn"]["status"],
                            "original",
                            token in out,
                            "extra",
                            bool(extra and extra in out),
                        )
                        break
        sock = root / "next.sock"


async def native(root):
    import re
    import subprocess

    mux = ["tmux", "-f", "/dev/null", "-S", str(root / "mux")]

    def screen():
        return subprocess.check_output([*mux, "capture-pane", "-p"], text=True)

    nonce = secrets.token_hex(5)
    subprocess.run(
        [
            *mux,
            "new-session",
            "-d",
            "-x",
            "140",
            "-y",
            "45",
            "codex",
            "--sandbox",
            "read-only",
            "Run only printenv CODEX_THREAD_ID then reply on one line with "
            + nonce
            + " followed by a space and the resulting UUID. No other actions.",
        ],
        check=True,
    )
    try:
        skipped = False
        for _ in range(45):
            await aio.sleep(1)
            view = screen()
            if (
                not skipped
                and "Hooks need review" in view
                and "enter confirm · esc skip" in view
            ):
                subprocess.run([*mux, "send-keys", "Escape"], check=True)
                skipped = True
                continue
            found = re.search(
                nonce + r" ([0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12})", screen()
            )
            if found:
                break
        else:
            log("no test ID", screen()[:140])
            return
        log("native TUI identified")
        await aio.sleep(2)
        v = secrets.token_hex(5)
        if sys.argv[1] == "native-server":
            async with unix_connect(sys.argv[2], proxy=None) as ws:
                peer = Peer(ws)
                await peer.init()
                sid = found[1]
                thread = (await peer.call("thread/read", threadId=sid))["thread"]
                log(
                    "before",
                    thread["status"]["type"],
                    "marker",
                    nonce in thread["preview"],
                )
                if thread["status"]["type"] != "idle" or nonce not in thread["preview"]:
                    raise RuntimeError("Expected idle test session")
                turn = (
                    await peer.call(
                        "turn/start",
                        threadId=sid,
                        input=text("No tools. Reply only " + v),
                    )
                )["turn"]
                log("turn/start", turn["status"])
                for _ in range(45):
                    await aio.sleep(1)
                    if "• " + v in screen():
                        log("reply visible in original TUI")
                        return
                raise TimeoutError("reply not detected")
        result = subprocess.run(
            [
                "codex",
                "queue",
                "--thread",
                found[1],
                "--message",
                "No tools. Reply only " + v,
            ],
            capture_output=True,
            timeout=15,
        )
        log("queue exit", result.returncode)
        for _ in range(40):
            await aio.sleep(1)
            if "• " + v in screen():
                log("native queue reply visible")
                return
        log("no visible reply", screen().count(v))
    finally:
        subprocess.run([*mux, "kill-server"], check=False)


async def main():
    with tempfile.TemporaryDirectory(prefix="cstm-") as d:
        async with aio.timeout(150):
            await {
                "approval": approval,
                "native": native,
                "native-server": native,
                "queue": tui,
                "agy-tools": agy_tools,
                "tui": tui,
                "agy": agy,
                "codex": codex,
            }[sys.argv[1]](Path(d))


if __name__ == "__main__":
    aio.run(main())
