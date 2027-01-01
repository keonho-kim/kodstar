# Purpose: Verify project writes and administrative MCP calls only in a disposable installation.
# Pattern: Protocol Integration Test.
# Usage: package.py supplies an isolated install or run this file with a binary path.
# Related: scripts/checks/mcp.py, scripts/release/package.py, crates/kodstar-cli/src/mcp/tools.rs.

from contextlib import contextmanager
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from mcp import CLIENT, line, request, server, tool


@contextmanager
def session(binary, root, env, access):
    args = [binary, "serve", "--root", root, "--access", access]
    with server(args, root, env) as proc:
        def send(data):
            proc.stdin.write(json.dumps(data).encode() + b"\n")

        send(request("initialize", {"protocolVersion": "2025-11-25", "clientInfo": CLIENT,
                                    "capabilities": {}}))
        assert "result" in json.loads(line(proc.stdout))
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        send(request("tools/list", {}, 2))
        catalog = {t["name"]: t["inputSchema"] for t in json.loads(line(proc.stdout))["result"]["tools"]}
        assert ("manage" in catalog) == (access != "current")

        def call(action, fail=False, **args):
            send(request("tools/call", tool(action, **args), 3))
            response = json.loads(line(proc.stdout))["result"]
            assert response.get("isError", False) == fail, (action, args, response.get("isError"))
            return response["structuredContent"]

        yield call
        proc.stdin.close()
        assert proc.wait(timeout=10) == 0


def check(binary, root, home, env):
    source = root / "main.rs"
    source.write_text("pub fn main_version() {}\n")
    with session(binary, root, env, "current") as call:
        assert call("find", name="main_version", fail=True)["code"] == "not_initialized"
        call("init", confirm=True, fail=True)
        assert not (root / ".kodstar").exists()
    with session(binary, root, env, "write") as call:
        assert "confirm" in call("init", fail=True)["message"]
        assert not (root / ".kodstar").exists()
        store = root / ".kodstar"
        store.mkdir()
        settings = store / "config.toml"
        settings.write_text("jobs=0\n")
        call("init", confirm=True, fail=True)
        assert call("status", fail=True)["code"] == "not_initialized"
        settings.unlink()
        assert call("init", confirm=True)["generation"] == 1
        assert (root / ".kodstar/index.sqlite").is_file()
        call("inspect", file="main.rs", all=True, limit=1, fail=True)
        assert call("inspect", file="main.rs", limit=200)["results"]
        source.write_text("pub fn changed() {}\n")
        result = call("inspect", file="main.rs", refresh="verify")
        assert [row["name"] for row in result["results"]] == ["changed"]
        call("init", full=True, verify=True, confirm=True)
        assert call("doctor")["results"]
        assert call("languages")["results"]
        broken = root / "broken.php"
        broken.write_text("<?php );")
        watched = call("watch", seconds=1)
        assert watched["results"] and not watched["complete"]
        assert "source_syntax_partial" in watched["reasons"]
        broken.unlink()
        assert len(call("cache-list")["results"]) == 1
        call("cache-clean", all=True, confirm=True, fail=True)
        call("uninstall", confirm="remove_kodstar", fail=True)
        call("cache-clean", confirm=True)
        assert not (root / ".kodstar/index.sqlite").exists()
        assert (root / ".kodstar/project.json").is_file()
        call("init", confirm=True)
    with session(binary, root, env, "current") as reader:
        reader("cache-clean", confirm=True, fail=True)
        reader("watch", seconds=1, fail=True)
        reader("init", confirm=True, fail=True)
        with session(binary, root, env, "admin") as blocked:
            blocked("uninstall", confirm="remove_kodstar", fail=True)
        assert binary.exists() and reader("status")["results"]
    with session(binary, root, env, "admin") as call:
        assert len(call("cache-list", all=True)["results"]) == 2
        call("cache-gc", dry_run=True)
        call("cache-gc", fail=True)
        call("cache-gc", confirm=True)
        call("cache-clean", all=True, confirm=True)
        assert not (root / ".kodstar/index.sqlite").exists()
        assert not list((home / ".kodstar").glob("*/index.sqlite"))
        call("uninstall", fail=True)
        call("uninstall", confirm=True, fail=True)
        assert binary.exists()
        result = call("uninstall", confirm="remove_kodstar")
        assert result["uninstalled"]
        call("status", fail=True)
    assert not binary.exists() and (root / ".kodstar/project.json").is_file()
    assert not (home / ".kodstar").exists()
    assert source.read_text() == "pub fn changed() {}\n"
    print("MCP project writes, protected administrative actions and uninstall passed.")


def main(binary):
    with tempfile.TemporaryDirectory(prefix="kodstar-mcp-admin-") as tmp:
        base = Path(tmp).resolve()
        home, root, other = base / "home", base / "project", base / "other"
        for directory in (home, root, other):
            directory.mkdir()
        env = dict(HOME=str(home), TMPDIR=tmp, PATH=os.environ["PATH"], SHELL="/bin/sh",
                   ZDOTDIR=str(home), XDG_CONFIG_HOME=str(home / ".config"))
        install = Path(__file__).resolve().parents[2] / "install.sh"
        subprocess.run([install, "--binary", binary], env=env, cwd=root, check=True,
                       stdout=subprocess.PIPE, timeout=60)
        installed = home / ".local/bin/kodstar"
        (other / "main.rs").write_text("pub fn other() {}\n")
        subprocess.run([installed, "init", "--yes", "--verbose", "false"], env=env,
                       cwd=other, check=True, stdout=subprocess.PIPE, timeout=30)
        check(installed, root, home, env)
        assert not (other / ".kodstar/index.sqlite").exists() and (other / "main.rs").is_file()


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
