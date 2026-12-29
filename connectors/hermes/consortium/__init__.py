"""Hermes native tool. Session identity comes from Hermes dispatch kwargs."""

import hashlib
import json
import shutil
import subprocess


def _call(binary, identity, method, params):
    # Keep DM bodies out of shell arguments. A short-lived process cannot
    # accidentally retain an earlier session when a gateway serves many chats.
    messages = [
        {
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "consortium-hermes", "version": "0.1.0"},
            },
        },
        {"method": "notifications/initialized"},
        {"id": 2, "method": method, "params": params},
    ]
    data = "".join(json.dumps({"jsonrpc": "2.0", **m}) + "\n" for m in messages)
    result = subprocess.run(
        [binary, "mcp", "--bind", "manual:hermes." + identity],
        input=data,
        capture_output=True,
        encoding="utf-8",
        timeout=20,
        check=True,
    )
    # Only LF delimits MCP records. Unicode line separators can be DM text.
    response = json.loads(result.stdout.rstrip("\n").rsplit("\n", 1)[-1])
    if response["id"] != 2:
        raise ValueError("wrong response ID")
    return response["result"]


def register(ctx):
    from hermes_constants import hermes_home_key

    binary = shutil.which("cstm")
    if not binary:
        raise RuntimeError("Install cstm on the Hermes host and add it to PATH.")
    tool = _call(binary, "schema", "tools/list", {})["tools"][0]

    def handle(args, *, session_id=None, **_context):
        if not isinstance(session_id, str) or not session_id.strip():
            return json.dumps(
                {"error": "No Hermes session ID. Cannot select an inbox."}
            )
        # A single Hermes process may serve multiple profiles. Resolve the
        # current dispatch scope, even when HERMES_HOME has not changed.
        profile = hermes_home_key()
        identity = hashlib.sha256(f"{profile}\0{session_id}".encode()).hexdigest()
        try:
            # Request one JSON object so the observer count reaches Hermes.
            if args.get("action") == "members":
                args = {"include_observers": False, **args}
            result = _call(
                binary,
                identity,
                "tools/call",
                {"name": "consortium", "arguments": args},
            )
            text = result["content"][0]["text"]
            return json.dumps({"error": text}) if result["isError"] else text
        except (OSError, subprocess.SubprocessError, ValueError, IndexError, KeyError):
            return json.dumps(
                {"error": "Cannot confirm cstm result. Check history before retrying."}
            )

    ctx.register_tool(
        name="consortium",
        toolset="consortium",
        handler=handle,
        schema={
            "name": "consortium",
            "description": tool["description"],
            "parameters": tool["inputSchema"],
        },
    )
