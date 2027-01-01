# Purpose: Exercise both MCP transports with isolated client and project state.
# Pattern: Protocol Integration Test.
# Usage: python3 -B scripts/checks/mcp.py path/to/kodstar
# Related: crates/kodstar-cli/src/mcp/mod.rs, scripts/release/package.py.

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection
import fcntl
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit


VERSION = "2026-07-28"
CLIENT = {"name": "kodstar-check", "version": "1"}
ACTIONS = ["map", "find", "inspect", "impact", "trace", "unused", "status"]


def tool(action, **params):
    return {"name": "search" if action in ACTIONS else "manage",
            "arguments": {"action": action, "params": params}}


INSPECT = tool("inspect", file="main.rs", refresh="none")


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


def stdio(child, root, initialize_project, binary, env):
    def send(message):
        child.stdin.write(json.dumps(message).encode() + b"\n")

    send(request("initialize", {"protocolVersion": "2025-11-25", "clientInfo": CLIENT,
                                "capabilities": {}}))
    initialized = json.loads(line(child.stdout))["result"]
    assert initialized["protocolVersion"] == "2025-11-25"
    assert initialized["instructions"] and str(root) not in initialized["instructions"]
    send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    # A client can connect before the developer initializes the checkout.
    send(request("tools/call", INSPECT, 20))
    pending = json.loads(line(child.stdout))["result"]
    assert pending["isError"] and pending["structuredContent"]["code"] == "not_initialized"
    cli = subprocess.run(
        [binary, "search", "inspect", "main.rs", "--no-refresh"], cwd=root, env=env,
        capture_output=True, timeout=30,
    )
    assert cli.returncode == 4 and not cli.stdout
    assert json.loads(cli.stderr) == pending["structuredContent"]
    assert not (root / ".kodstar").exists()
    initialize_project()
    send(request("tools/list", {}, 2))
    send(request("tools/call", INSPECT, 3))
    replies = [json.loads(line(child.stdout)) for _ in range(2)]
    results = {r["id"]: r["result"] for r in replies}
    schemas = {t["name"]: t["inputSchema"] for t in results[2]["tools"]}
    assert list(schemas) == ["search"]
    assert schemas["search"]["required"] == ["action"]
    group = schemas["search"]["properties"]
    assert group["action"]["enum"] == ACTIONS
    fields = group["params"]["properties"]
    assert "calls" in fields["relations"]["items"]["enum"]
    assert fields["limit"]["maximum"] == 200
    assert results[3]["structuredContent"]["schema_version"] == 5
    # Compare the entire agent payload, including limits, metadata and freshness.
    cli = subprocess.run(
        [binary, "search", "inspect", "main.rs", "--no-refresh"], cwd=root, env=env,
        capture_output=True, timeout=30, check=True,
    )
    assert not cli.stderr and json.loads(cli.stdout) == results[3]["structuredContent"]
    rows = results[3]["structuredContent"]["results"]
    assert {row["name"] for row in rows} == {"one", "two"}
    for number, action in enumerate(("map", "unused", "map", "unused"), 40):
        send(request("tools/call", tool(action, refresh="none"), number))
        payload = json.loads(line(child.stdout))["result"]["structuredContent"]
        cli = subprocess.run([binary, "search", action, "--no-refresh"], cwd=root, env=env,
                             capture_output=True, check=True, timeout=30)
        assert payload == json.loads(cli.stdout)
        if action == "map":
            assert payload["coverage"]["analyzed_files"] == 1
            assert {row["kind"] for row in payload["results"]} == {"module", "hub"}
        else:
            assert payload["visited_count"] == 0 and not payload["results"]
    # Alternate queries on one generation to check the scope on a reused reader.
    flow = tool("inspect", file="main.rs", name="two", view="flow", refresh="none")
    send(request("tools/call", flow, 29))
    early = json.loads(line(child.stdout))["result"]["structuredContent"]
    cli = subprocess.run([binary, "search", "inspect", "main.rs", "two", "--view", "flow", "--no-refresh"],
                         cwd=root, env=env, capture_output=True, check=True, timeout=30)
    assert early == json.loads(cli.stdout)
    assert early["results"][0]["kind"] == "return"
    broken = root / "broken.php"
    broken.write_text("<?php );")
    status = subprocess.run([binary, "search", "status"], cwd=root, env=env, capture_output=True, timeout=30)
    assert status.returncode == 3 and not json.loads(status.stdout)["complete"]
    for number, name in enumerate(("main.rs", "broken.php", "main.rs"), 30):
        cli = subprocess.run([binary, "search", "inspect", name, "--no-refresh"], cwd=root, env=env,
                             capture_output=True, timeout=30)
        params = tool("inspect", file=name, refresh="none")
        send(request("tools/call", params, number))
        payload = json.loads(line(child.stdout))["result"]["structuredContent"]
        assert json.loads(cli.stdout) == payload
        assert payload["coverage"]["partial_files"] == 1
        assert payload["complete"] == (name == "main.rs")
        assert payload["reasons"] == ([] if name == "main.rs" else ["source_syntax_partial"])
        assert cli.returncode == (0 if name == "main.rs" else 3)
    broken.unlink()
    subprocess.run([binary, "search", "status"], cwd=root, env=env, check=True,
                   capture_output=True, timeout=30)
    # Hold publication until we observe backpressure. A saved read still has spare workers.
    writer = root / ".kodstar" / "writer.lock"
    with writer.open("rb") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        pending = set(range(10, 30))
        for number in pending:
            send(request("tools/call", tool("map", refresh="verify"), number))

        def expect_busy(reply):
            pending.remove(reply["id"])
            error = reply["result"]["structuredContent"]
            assert error["code"] == "busy" and error["retryable"]

        expect_busy(json.loads(line(child.stdout)))
        send(request("tools/call", INSPECT, 5))
        reply = json.loads(line(child.stdout))
        while reply["id"] != 5:
            expect_busy(reply)
            reply = json.loads(line(child.stdout))
        assert reply["result"]["structuredContent"].get("results") == rows, reply
        assert json.loads(reply["result"]["content"][0]["text"]) == reply["result"]["structuredContent"]
        for number in pending:
            send({"jsonrpc": "2.0", "method": "notifications/cancelled",
                  "params": {"requestId": number, "reason": "stop"}})
        send(request("tools/list", {}, 6))
        reply = json.loads(line(child.stdout))
        while reply.get("id") != 6:
            pending.remove(reply["id"])
            assert "error" in reply or reply["result"].get("isError")
            reply = json.loads(line(child.stdout))
        child.stdin.close()
        assert child.wait(timeout=3) == 0
    return rows


def http(child, root, reference, admin=False):
    prefix, path = line(child.stderr).decode().strip().split(" credentials ", 1)
    url = urlsplit(prefix.split()[-1])
    file = Path(path)
    assert file.stat().st_mode & 0o077 == 0
    tokens = json.loads(file.read_text())
    assert set(tokens) == ({"current", "write", "admin"} if admin else {"current"})
    assert len(set(tokens.values())) == len(tokens)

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
        for scope in ("write", "admin"):
            catalog = {t["name"]: t["inputSchema"] for t in post("tools/list", {}, scope)["tools"]}
            assert set(catalog) == {"search", "manage"}
            actions = catalog["manage"]["properties"]["action"]["enum"]
            assert ("uninstall" in actions) == (scope == "admin")
        cleanup = tool("cache-clean", all=True, confirm=True)
        uninstall = tool("uninstall", confirm="remove_kodstar")
        for scope in ("current", "write"):
            assert post("tools/call", cleanup, scope)["isError"]
            assert post("tools/call", uninstall, scope)["isError"]
        assert post("tools/call", tool("uninstall"), "admin")["isError"]
        params = tool("init", confirm=True)
        assert post("tools/call", params, "current")["isError"]
        assert post("tools/call", params, "write")["structuredContent"]["complete"]
        params = tool("cache-list", all=True)
        assert post("tools/call", params, "admin")["structuredContent"]["results"]
        return file

    post("tools/list", {}, access=None, status=401)
    post("tools/list", {}, extra={"Authorization": "Bearer invalid"}, status=401)
    post("tools/list", {}, extra={"Origin": "https://untrusted.invalid"}, status=403)
    post("tools/list", {}, extra={"Host": "untrusted.invalid"}, status=403)
    post("tools/list", {}, verb="GET", status=405)
    post("tools/list", {}, verb="DELETE", status=405)
    post("tools/call", tool("find", name="a"*65536), status=413)
    assert post("server/discover", {})["instructions"]
    current = {t["name"]: t["inputSchema"] for t in post("tools/list", {})["tools"]}
    assert list(current) == ["search"]
    for invalid in (tool("impact"), {"name": "search", "arguments": {"name": "one"}},
                    {"name": "search", "arguments": {"action": "map", "params": None}},
                    tool("status", name="one"), tool("unused", file="main.rs")):
        assert post("tools/call", invalid)["isError"]
    impact = post("tools/call", tool("impact", file="main.rs", name="one"))
    assert impact["structuredContent"]["complete"]
    for args in [{"file": "../secret.rs"}, {"file": "outside.rs"}, {"root": ".."},
                 {"file": "/etc/passwd"}, {"file": ".kodstar/notes"},
                 {"file": "nested/.kodstar/index.sqlite"},
                 {"limit": 0}, {"limit": 201}]:
        params = tool("inspect", **{"file": "main.rs", **args})
        assert post("tools/call", params)["isError"]
    # An agent can correct a rejected request without receiving raw input in the error.
    for arguments, field in [
        ({"view": "explain", "file": "main.rs"}, "name"),
        ({"file": "main.rs", "name": "one", "at": [1, 0]}, "at"),
        ({"file": "main.rs", "name": "one", "direction": "private-value"}, "direction"),
        ({"file": "main.rs", "name": "one", "relations": ["private-value"]}, "relations"),
        ({"file": "../private-value"}, "file"),
        ({"file": "main.rs", "private-value": True}, "file"),
    ]:
        reply = post("tools/call", tool("inspect", **arguments))
        error = reply["structuredContent"]
        assert reply["isError"] and error["code"] == "invalid_arguments" and not error["retryable"]
        assert field in error["message"] and "private-value" not in json.dumps(reply)
    # Follow an agent's normal discovery flow using only returned selectors.
    search = post("tools/call", tool("find", name="on", mode="prefix"))
    hit = next(row for row in search["structuredContent"]["results"] if row["name"] == "one")
    selector = {k: hit[k] for k in ("file", "name", "at")}
    auto = post("tools/call", tool("inspect", file=hit["file"]))["structuredContent"]
    assert any(row["name"] == "one" for row in auto["results"])
    links = post("tools/call", tool("inspect", **selector))["structuredContent"]
    assert any(row["source"]["name"] == "two" for row in links["results"])
    corrected = tool("inspect", **selector, direction="in", relations=["calls"], sites=True)
    result = post("tools/call", corrected)["structuredContent"]
    assert result["complete"] and result["results"][0]["source"]["name"] == "two"
    assert result["freshness"] == "metadata_checked"
    caller = result["results"][0]["source"]
    trace = {"from": f"{caller['file']}::{caller['name']}",
             "to": f"{hit['file']}::{hit['name']}", "relations": ["calls"],
             "direction": "out", "refresh": "none"}
    for action, arguments in (("trace", trace), ("impact", {**selector, "depth": 1, "refresh": "none"})):
        response = post("tools/call", tool(action, **arguments))["structuredContent"]
        assert response["generation"] == result["generation"]
        assert response["complete"] and response["results"]
    saved = post("tools/call", INSPECT)["structuredContent"]
    assert saved["freshness"] == "not_checked" and saved["results"] == reference
    status = post("tools/call", tool("status"))["structuredContent"]
    assert status["schema_version"] == 5
    assert status["freshness"] == "metadata_checked"
    params = tool("inspect", file="main.rs", limit=1)
    summary = post("tools/call", params)["structuredContent"]
    assert summary["truncated"] and not summary["complete"] and summary["result_count"] == 1
    assert "result_limit" in summary["reasons"]

    # Concurrent clients reuse the same JSON-RPC ID with distinct tool parameters.
    def lookup(name):
        params = tool("find", name=name, refresh="none")
        result = post("tools/call", params)["structuredContent"]
        assert [row["name"] for row in result["results"]] == [name]

    with ThreadPoolExecutor(max_workers=6) as pool:
        list(pool.map(lookup, ["one", "two"]*4))
    params = {**tool("map", refresh="verify"),
              "_meta": {"progressToken": 7}}
    assert post("tools/call", params)["structuredContent"]["complete"]
    # A replacement directory at the original path is outside this server's binding.
    root.rename(root.parent / "original")
    root.mkdir()
    (root / "main.rs").write_text("fn private_replacement() {}")
    for params in (INSPECT, tool("map")):
        result = post("tools/call", params)
        assert result["isError"] and "private_replacement" not in json.dumps(result)
    return file


def main(binary):
    with tempfile.TemporaryDirectory(prefix="kodstar-mcp-") as tmp:
        root = Path(tmp).resolve() / "project"
        root.mkdir()
        env = dict(os.environ, HOME=tmp, TMPDIR=tmp)
        (root / "main.rs").write_text("pub fn one() {}\npub fn two() { one(); }\n")
        (root.parent / "secret.rs").write_text("fn private() {}")
        (root / "outside.rs").symlink_to(root.parent / "secret.rs")
        def initialize_project():
            subprocess.run([binary, "init", "--yes", "--verbose", "false"], cwd=root, env=env,
                           stdout=subprocess.DEVNULL, timeout=60, check=True)

        args = [binary, "serve", "--root", root, "--transport"]
        with server([binary, "serve", "--root", root], root, env) as child:
            reference = stdio(child, root, initialize_project, binary, env)
        with server([*args, "http", "--bind", "127.0.0.1:0", "--access", "admin"], root, env) as child:
            credentials = http(child, root, reference, admin=True)
        assert not credentials.exists()
        with server([*args, "http", "--bind", "127.0.0.1:0"], root, env) as child:
            credentials = http(child, root, reference)
        assert not credentials.exists()
    print("MCP stdio, HTTP/SSE, authorization, parallel reads and shutdown passed.")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
