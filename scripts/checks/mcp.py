# Purpose: Exercise both MCP transports with isolated client and project state.
# Pattern: Protocol Integration Test.
# Usage: python3 -B scripts/checks/mcp.py path/to/kodstar
# Related: crates/kodstar-cli/src/mcp/mod.rs, scripts/release/package.py.

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from http.client import HTTPConnection
import fcntl
import json
import sqlite3
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit


VERSION = "2026-07-28"
CLIENT = {"name": "kodstar-check", "version": "1"}
INSPECT = {"name": "inspect", "arguments": {
    "file": "main.rs", "kind": "symbols", "refresh": "none",
}}


def request(method, params, number=1):
    return {"jsonrpc": "2.0", "id": number, "method": method, "params": params}


@contextmanager
def server(command, root, env):
    with subprocess.Popen(command, cwd=root, env=env, bufsize=0, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
            try:
                code = child.wait(timeout=10)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
                raise
        assert code == 0, code


def line(stream):
    if not select.select([stream], [], [], 15)[0]:
        raise TimeoutError("no response from MCP server")
    data = stream.readline(1024*1024 + 1)
    assert data.endswith(b"\n"), "incomplete MCP response"
    return data


def stdio(child, root):
    def send(message):
        child.stdin.write(json.dumps(message).encode() + b"\n")

    send(request("initialize", {"protocolVersion": "2025-11-25", "clientInfo": CLIENT,
                                "capabilities": {}}))
    initialized = json.loads(line(child.stdout))["result"]
    assert initialized["protocolVersion"] == "2025-11-25"
    assert initialized["instructions"] and str(root) not in initialized["instructions"]
    send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    send(request("tools/list", {}, 2))
    send(request("tools/call", INSPECT, 3))
    replies = [json.loads(line(child.stdout)) for _ in range(2)]
    results = {r["id"]: r["result"] for r in replies}
    schemas = {t["name"]: t["inputSchema"] for t in results[2]["tools"]}
    assert len(schemas) == 7
    assert schemas["status"]["properties"]["refresh"]["default"] == "none"
    inspect = schemas["inspect"]["properties"]
    assert inspect["refresh"]["default"] == "metadata"
    assert "calls" in inspect["relations"]["items"]["enum"]
    assert "undirected" not in inspect["direction"]["enum"]
    assert "since" in schemas["impact"]["properties"]
    rows = results[3]["structuredContent"]["results"]
    assert {row["name"] for row in rows} == {"one", "two"}
    # A fresh request must wait. A stored read and cancellation must still get through.
    with (root / ".kodstar/repository.lock").open("rb") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        send(request("tools/call", {"name": "overview", "arguments": {"refresh": "verify"}}, 4))
        send(request("tools/call", INSPECT, 5))
        reply = json.loads(line(child.stdout))
        assert reply["id"] == 5 and reply["result"]["structuredContent"]["results"] == rows
        send({"jsonrpc": "2.0", "method": "notifications/cancelled",
              "params": {"requestId": 4, "reason": "stop"}})
        send(request("tools/list", {}, 6))
        reply = json.loads(line(child.stdout))
        if reply.get("id") == 4:
            assert "error" in reply or reply["result"].get("isError")
            reply = json.loads(line(child.stdout))
        assert reply["id"] == 6
        child.stdin.close()
        assert child.wait(timeout=3) == 0
    return rows


def http(child, root, reference, admin=False):
    prefix, path = line(child.stderr).decode().strip().split(" credentials ", 1)
    url = urlsplit(prefix.split()[-1])
    file = Path(path)
    assert file.stat().st_mode & 0o077 == 0
    tokens = json.loads(file.read_text())
    assert len(set(tokens.values())) == (5 if admin else 3)

    def post(method, params, access="current", extra=None, status=200, verb="POST"):
        headers = {"Accept": "application/json, text/event-stream",
                   "Content-Type": "application/json", "Mcp-Method": method,
                   "Mcp-Protocol-Version": VERSION}
        if access:
            headers["Authorization"] = "Bearer " + tokens[access]
        if "name" in params:
            headers["Mcp-Name"] = params["name"]
        headers.update(extra or {})
        meta = {"io.modelcontextprotocol/protocolVersion": VERSION,
                "io.modelcontextprotocol/clientInfo": CLIENT,
                "io.modelcontextprotocol/clientCapabilities": {}, **params.get("_meta", {})}
        body = json.dumps(request(method, {**params, "_meta": meta}))
        conn = HTTPConnection(url.hostname, url.port, timeout=15)
        try:
            conn.request(verb, url.path, body=body, headers=headers)
            reply = conn.getresponse()
            assert reply.status == status, (method, status, reply.status)
            if status != 200:
                return
            data = reply.read(2*1024*1024)
            assert str(root).encode() not in data
            assert all(token.encode() not in data for token in tokens.values())
            if "progressToken" in meta:
                assert reply.getheader("Content-Type").startswith("text/event-stream")
                events = [json.loads(s[5:]) for s in data.splitlines()
                          if s.startswith(b"data:") and s[5:].strip()]
                assert any(e.get("method") == "notifications/progress" for e in events)
                assert sum("id" in e for e in events) == 1
                return events[-1]["result"]
            return json.loads(data)["result"]
        finally:
            conn.close()

    if admin:
        assert "uninstall" not in {tool["name"] for tool in post("tools/list", {}, "write")["tools"]}
        assert "uninstall" in {tool["name"] for tool in post("tools/list", {}, "admin")["tools"]}
        cleanup = {"name": "cache", "arguments": {"action": "clean", "all": True, "confirm": True}}
        uninstall = {"name": "uninstall", "arguments": {"confirm": "remove_all_histories"}}
        for scope in ("current", "history", "source", "write"):
            assert post("tools/call", cleanup, scope)["isError"]
            assert post("tools/call", uninstall, scope)["isError"]
        assert post("tools/call", {"name": "uninstall"}, "admin")["isError"]
        params = {"name": "history", "arguments": {"action": "save", "name": "web"}}
        assert post("tools/call", params, "source")["isError"]
        assert post("tools/call", params, "write")["structuredContent"]["summary"]["complete"]
        params = {"name": "cache", "arguments": {"action": "list", "all": True}}
        assert post("tools/call", params, "admin")["structuredContent"]["results"]
        return file

    post("tools/list", {}, access=None, status=401)
    post("tools/list", {}, extra={"Authorization": "Bearer invalid"}, status=401)
    post("tools/list", {}, extra={"Origin": "https://untrusted.invalid"}, status=403)
    post("tools/list", {}, extra={"Host": "untrusted.invalid"}, status=403)
    post("tools/list", {}, verb="GET", status=405)
    post("tools/list", {}, verb="DELETE", status=405)
    post("tools/call", {"name": "search", "arguments": {"name": "a"*65536}}, status=413)
    current_guide = post("server/discover", {})["instructions"]
    history_guide = post("server/discover", {}, "history")["instructions"]
    assert "since" not in current_guide and "since" in history_guide
    current = {t["name"]: t["inputSchema"] for t in post("tools/list", {})["tools"]}
    assert len(current) == 6
    assert "file" in current["impact"]["required"]
    assert "since" not in current["impact"]["properties"]
    assert len(post("tools/list", {}, "history")["tools"]) == 7
    for args in [{"file": "../secret.rs"}, {"file": "outside.rs"}, {"root": ".."},
                 {"file": "/etc/passwd"}, {"file": ".kodstar/repository.sqlite"},
                 {"revision": "c1"}, {"limit": 0}, {"limit": 201}]:
        params = {**INSPECT, "arguments": {**INSPECT["arguments"], **args}}
        assert post("tools/call", params)["isError"]
    for scope, action in [("current", "list"), ("history", "diff")]:
        params = {"name": "history", "arguments": {"action": action}}
        assert post("tools/call", params, scope)["isError"]
    # An agent can correct a rejected request without receiving raw input in the error.
    for arguments, field in [
        ({"kind": "refs", "file": "main.rs"}, "name"),
        ({"kind": "refs", "file": "main.rs", "name": "one", "at": [1, 0]}, "at"),
        ({"kind": "refs", "file": "main.rs", "name": "one", "direction": "out"}, "direction"),
        ({"kind": "refs", "file": "main.rs", "name": "one", "relations": ["private-value"]}, "relations"),
        ({"kind": "symbols", "file": "../private-value"}, "file"),
        ({"kind": "symbols", "file": "main.rs", "private-value": True}, "file"),
    ]:
        reply = post("tools/call", {"name": "inspect", "arguments": arguments})
        error = reply["structuredContent"]
        assert reply["isError"] and error["code"] == "invalid_arguments" and not error["retryable"]
        assert field in error["message"] and "private-value" not in json.dumps(reply)
    corrected = {"name": "inspect", "arguments": {
        "kind": "refs", "file": "main.rs", "name": "one", "relations": ["calls"], "sites": True}}
    result = post("tools/call", corrected)["structuredContent"]
    assert result["summary"]["complete"] and result["results"][0]["source"]["name"] == "two"
    assert result["metadata"]["freshness"] == "metadata_checked"
    saved = post("tools/call", INSPECT)["structuredContent"]
    assert saved["metadata"]["freshness"] == "not_checked" and saved["results"] == reference
    status = post("tools/call", {"name": "status", "arguments": {}})["structuredContent"]
    assert status["metadata"]["freshness"] == "not_checked"
    params = {**INSPECT, "arguments": {**INSPECT["arguments"], "limit": 1}}
    summary = post("tools/call", params)["structuredContent"]["summary"]
    assert summary["truncated"] and not summary["complete"] and summary["result_count"] == 1
    assert "result_limit" in summary["reasons"]

    # Concurrent clients reuse the same JSON-RPC ID with distinct tool parameters.
    def lookup(name):
        params = {"name": "search", "arguments": {"name": name, "refresh": "none"}}
        result = post("tools/call", params)["structuredContent"]
        assert [row["name"] for row in result["results"]] == [name]

    with ThreadPoolExecutor(max_workers=6) as pool:
        list(pool.map(lookup, ["one", "two"]*4))
    params = {"name": "overview", "arguments": {"refresh": "verify"},
              "_meta": {"progressToken": 7}}
    assert post("tools/call", params)["structuredContent"]["summary"]["complete"]
    # Simulate a local checkout interrupted after recording its recovery marker.
    with closing(sqlite3.connect(root / ".kodstar/repository.sqlite")) as db:
        with db:
            db.execute("INSERT INTO checkout(singleton,target) VALUES(1,1)")
        for params in (INSPECT, {"name": "overview", "arguments": {}}):
            result = post("tools/call", params)
            assert result["structuredContent"]["code"] == "recovery_required"
        assert db.execute("SELECT target FROM checkout").fetchone() == (1,)
        with db:
            db.execute("DELETE FROM checkout")
            db.execute("UPDATE repository SET identity=?", ("a"*64,))
        result = post("tools/call", INSPECT)
        assert result["structuredContent"]["code"] == "operation_failed"
    return file


def main(binary):
    with tempfile.TemporaryDirectory(prefix="kodstar-mcp-") as tmp:
        root = Path(tmp).resolve() / "project"
        root.mkdir()
        env = dict(os.environ, HOME=tmp, TMPDIR=tmp)
        (root / "main.rs").write_text("pub fn one() {}\npub fn two() { one(); }\n")
        (root.parent / "secret.rs").write_text("fn private() {}")
        (root / "outside.rs").symlink_to(root.parent / "secret.rs")
        subprocess.run([binary, "init", "--yes", "--verbose", "false"], cwd=root, env=env,
                       stdout=subprocess.DEVNULL, timeout=60, check=True)
        args = [binary, "serve", "--protocol", "mcp", "--root", root, "--transport"]
        with server([*args, "stdio"], root, env) as child:
            reference = stdio(child, root)
        with server([*args, "http", "--bind", "127.0.0.1:0", "--access", "admin"], root, env) as child:
            credentials = http(child, root, reference, admin=True)
        assert not credentials.exists()
        with server([*args, "http", "--bind", "127.0.0.1:0"], root, env) as child:
            credentials = http(child, root, reference)
        assert not credentials.exists()
    print("MCP stdio, HTTP/SSE, authorization, parallel reads and shutdown passed.")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
