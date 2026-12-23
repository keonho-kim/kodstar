# Purpose: Verify project writes and administrative MCP calls only in a disposable installation.
# Pattern: Protocol Integration Test.
# Usage: python3 -B scripts/checks/mcp_management.py path/to/kodstar
# Related: scripts/checks/mcp.py, crates/kodstar-cli/src/mcp/tools.rs.

from contextlib import closing, contextmanager
import sqlite3
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from mcp import CLIENT, line, request, server


@contextmanager
def session(binary, root, env, access):
    args = [binary, "serve", "--protocol", "mcp", "--transport", "stdio",
            "--root", root, "--access", access]
    with server(args, root, env) as proc:
        def send(data):
            proc.stdin.write(json.dumps(data).encode() + b"\n")

        send(request("initialize", {"protocolVersion": "2025-11-25", "clientInfo": CLIENT,
                                    "capabilities": {}}))
        assert "result" in json.loads(line(proc.stdout))
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        send(request("tools/list", {}, 2))
        tools = {t["name"] for t in json.loads(line(proc.stdout))["result"]["tools"]}
        assert ("uninstall" in tools) == (access == "admin")

        def call(tool, fail=False, **args):
            send(request("tools/call", {"name": tool, "arguments": args}, 3))
            response = json.loads(line(proc.stdout))["result"]
            assert response.get("isError", False) == fail, (tool, args, response.get("isError"))
            return response["structuredContent"]

        yield call
        proc.stdin.close()
        assert proc.wait(timeout=10) == 0


def check(binary, root, home, env):
    source = root / "main.rs"
    source.write_text("pub fn main_version() {}\n")
    with session(binary, root, env, "write") as call:
        assert "confirm" in call("init", fail=True)["message"]
        assert not (root / ".kodstar").exists()
        assert call("init", confirm=True)["metadata"]["history"]["checkpoint"] == "c1"
        call("inspect", kind="symbols", file="main.rs", all=True, limit=1, fail=True)
        assert call("inspect", kind="symbols", file="main.rs", all=True)["results"]
        assert "name" in call("history", action="save", fail=True)["message"]
        call("history", action="save", name="stable")
        assert "to" in call("history", action="graph_diff", fail=True, **{"from": "stable"})["message"]
        assert "revision" in call("impact", since="stable", revision="c1", fail=True)["message"]
        assert "name" in call("branch", action="create", fail=True)["message"]
        call("branch", action="create", name="feature")
        assert len(call("branch", action="list")["results"]) == 2
        source.write_text("pub fn unsaved() {}\n")
        call("branch", action="switch", name="feature", fail=True)
        assert "unsaved" in source.read_text()
        call("branch", action="switch", name="feature", confirm=True)
        assert "main_version" in source.read_text()
        source.write_text("pub fn changed() {}\n")
        call("history", action="save", name="after")
        call("history", action="graph_diff", **{"from": "stable", "to": "after"})
        call("history", action="restore", revision="stable", path="../bad.rs", confirm=True, fail=True)
        assert "changed" in source.read_text()
        call("history", action="restore", revision="stable", path="main.rs", confirm=True)
        assert "main_version" in source.read_text()
        call("history", action="restore", revision="after", confirm=True)
        assert "changed" in source.read_text()
        call("branch", action="delete", name="feature", confirm=True, fail=True)
        call("branch", action="switch", name="main", confirm=True)
        assert "unsaved" in source.read_text()
        call("branch", action="delete", name="feature", confirm=True)
        assert len(call("branch", action="list")["results"]) == 1
        call("init", full=True, verify=True, confirm=True)
        assert call("doctor")["results"]
        assert call("languages")["results"]
        assert call("watch", seconds=1)["results"]
        assert len(call("cache", action="list")["results"]) == 1
        call("cache", action="clean", all=True, confirm=True, fail=True)
        call("uninstall", confirm="remove_all_histories", fail=True)
        call("cache", action="clean", confirm=True)
        call("init", confirm=True)
    with session(binary, root, env, "source") as call:
        call("history", action="save", name="denied", fail=True)
        call("branch", action="create", name="denied", fail=True)
        call("history", action="restore", revision="stable", confirm=True, fail=True)
        call("init", confirm=True, fail=True)
    with session(binary, root, env, "source") as reader:
        with session(binary, root, env, "admin") as blocked:
            blocked("uninstall", confirm="remove_all_histories", fail=True)
        assert binary.exists() and reader("status")["results"]
    with session(binary, root, env, "admin") as call:
        assert len(call("cache", action="list", all=True)["results"]) == 2
        call("cache", action="gc", dry_run=True)
        call("cache", action="gc", fail=True)
        call("cache", action="gc", confirm=True)
        call("cache", action="clean", all=True, confirm=True)
        assert not list((home / ".kodstar").glob("*/index.sqlite"))
        call("uninstall", fail=True)
        call("uninstall", confirm=True, fail=True)
        assert binary.exists()
        result = call("uninstall", confirm="remove_all_histories")
        assert result["uninstalled"]
        call("status", fail=True)
    assert not binary.exists() and not (root / ".kodstar").exists()
    assert not (home / ".kodstar").exists()
    assert "unsaved" in source.read_text()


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
        # Exercise a real format upgrade without changing the registered identity.
        with closing(sqlite3.connect(other / ".kodstar/repository.sqlite")) as db:
            db.executescript("""
                PRAGMA foreign_keys=OFF;
                CREATE TEMP TABLE saved_entries AS SELECT * FROM entries;
                DROP TRIGGER entries_insert;
                DROP VIEW entries;
                DROP TABLE entry_rows;
                DROP TABLE paths;
                CREATE TABLE entries(checkpoint INTEGER NOT NULL REFERENCES checkpoints(id),path BLOB NOT NULL,blob INTEGER REFERENCES blobs(id),mode INTEGER NOT NULL,kind TEXT NOT NULL,PRIMARY KEY(checkpoint,path)) WITHOUT ROWID;
                INSERT INTO entries SELECT * FROM saved_entries;
                DROP TABLE saved_entries;
                CREATE INDEX entries_path ON entries(path,checkpoint);
                CREATE TABLE saved_blobs(id INTEGER PRIMARY KEY,hash TEXT UNIQUE,size INTEGER NOT NULL DEFAULT 0);
                INSERT INTO saved_blobs SELECT id,lower(hex(hash)),size FROM blobs;
                DROP TABLE blobs;
                ALTER TABLE saved_blobs RENAME TO blobs;
                PRAGMA foreign_keys=ON;
            """)
            db.execute("PRAGMA user_version=5")
        with session(installed, other, env, "write") as call:
            call("history", action="upgrade", fail=True)
            upgraded = call("history", action="upgrade", confirm=True)
            assert upgraded["results"][0]["checkpoint"] == "c1"
        check(installed, root, home, env)
        assert not (other / ".kodstar").exists() and (other / "main.rs").is_file()
    print("MCP project writes, protected administrative actions and uninstall passed.")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
