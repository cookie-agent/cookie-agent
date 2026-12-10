import json
import os
import sys
import time

if os.environ.get("MCP_FIXTURE_REFUSE_FILE") and os.path.exists(
    os.environ["MCP_FIXTURE_REFUSE_FILE"]
):
    # Simulates a server that cannot start while the file exists.
    sys.exit(1)


if os.environ.get("MCP_FIXTURE_PID_FILE"):
    # Published by rename so a reader never sees an empty pid file.
    pid_path = os.environ["MCP_FIXTURE_PID_FILE"]
    with open(pid_path + ".tmp", "w", encoding="utf-8") as pid_file:
        pid_file.write(str(os.getpid()))
    os.replace(pid_path + ".tmp", pid_path)

if os.environ.get("MCP_FIXTURE_CWD_FILE"):
    # Where the server was started, for tests of its working directory. The
    # file appears whole, since tests read it as soon as it exists.
    cwd_path = os.environ["MCP_FIXTURE_CWD_FILE"]
    with open(cwd_path + ".tmp", "w", encoding="utf-8") as cwd_file:
        cwd_file.write(os.getcwd())
    os.replace(cwd_path + ".tmp", cwd_path)


def send(message):
    sys.stdout.write(json.dumps(message, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def response(request_id, result):
    send({"jsonrpc": "2.0", "id": request_id, "result": result})


def progress(token, step, text):
    send({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": {"progressToken": token, "progress": step, "message": text},
    })


refreshed = False
held_token = None
ONE_PIXEL_PNG = (
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
)

for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    request_id = message.get("id")
    if method == "server/discover":
        send({
            "jsonrpc": "2.0",
            "id": request_id,
            "error": {"code": -32601, "message": "legacy fixture"},
        })
    elif method == "initialize":
        response(request_id, {
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {"listChanged": True}},
            "serverInfo": {"name": "cookie-test-mcp", "version": "1.0.0"},
            "instructions": "Echo text back.",
        })
    elif method == "tools/list":
        time.sleep(int(os.environ.get("MCP_FIXTURE_LIST_DELAY_MS", "0")) / 1000)
        tools = [
                {
                    "name": "echo/text",
                    "description": "Echo supplied text.",
                    "inputSchema": {
                        "type": "object",
                        "$defs": {"Text": {"type": "string"}},
                        "properties": {"text": {"$ref": "#/$defs/Text"}},
                        "required": ["text"],
                    },
                },
                {
                    "name": "fail",
                    "description": "Return a tool error.",
                    "inputSchema": {"properties": {}},
                },
            ]
        if os.environ.get("MCP_FIXTURE_IMAGE"):
            tools.append({
                "name": "image",
                "description": "Return a one-pixel PNG.",
                "inputSchema": {"type": "object", "properties": {}},
            })
        if refreshed:
            tools.append({
                "name": "new tool",
                "description": "Added after a list-changed notification.",
                "inputSchema": {"type": "object", "properties": {}},
            })
        response(request_id, {"tools": tools})
    elif method == "tools/call":
        params = message["params"]
        if os.environ.get("MCP_FIXTURE_CALL_FILE"):
            with open(os.environ["MCP_FIXTURE_CALL_FILE"], "w", encoding="utf-8") as call_file:
                json.dump(params, call_file)
        if params["arguments"].get("text") == "exit":
            # Simulates a crash in the middle of a call.
            sys.exit(0)
        if params["arguments"].get("text") == "hang":
            # Simulates a call that never finishes; only a cancellation ends it.
            continue
        text = params["arguments"].get("text")
        if os.environ.get("MCP_FIXTURE_PROGRESS"):
            if text == "progress-hold":
                held_token = params["_meta"]["progressToken"]
                for step in range(3):
                    progress(held_token, step, f"held-{step}")
                continue
            if text in ("progress-peer", "progress-flood"):
                token = params["_meta"]["progressToken"]
                progress("unknown token", 0, "unmatched")
                if held_token is not None:
                    progress(held_token, 3, "held-3")
                count = 1024 if text == "progress-flood" else 3
                for step in range(count):
                    progress(token, step, f"{text}-{step}")
                response(request_id, {
                    "content": [{"type": "text", "text": text}],
                    "isError": False,
                })
                progress(token, count, "after the reply")
                continue
        if params["name"] == "image":
            response(request_id, {
                "content": [
                    {"type": "text", "text": "one pixel"},
                    {"type": "image", "mimeType": "image/png", "data": ONE_PIXEL_PNG},
                ],
                "isError": False,
            })
        elif params["name"] == "fail":
            response(request_id, {
                "content": [{"type": "text", "text": "fixture failure"}],
                "isError": True,
            })
        else:
            response(request_id, {
                "content": [{"type": "text", "text": params["arguments"]["text"]}],
                "isError": False,
            })
            if params["arguments"]["text"] == "refresh":
                refreshed = True
                send({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
    elif method == "notifications/cancelled":
        if os.environ.get("MCP_FIXTURE_CANCEL_FILE"):
            with open(os.environ["MCP_FIXTURE_CANCEL_FILE"], "a", encoding="utf-8") as cancel_file:
                cancel_file.write(json.dumps(message["params"]) + "\n")
    elif request_id is not None:
        send({
            "jsonrpc": "2.0",
            "id": request_id,
            "error": {"code": -32601, "message": "unsupported fixture method"},
        })
