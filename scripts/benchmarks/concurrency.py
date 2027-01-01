# Purpose: Compare latency and semantic results of concurrent independent MCP clients.
# Pattern: Benchmark Driver.
# Usage: python3 scripts/benchmarks/concurrency.py --baseline PATH --candidate PATH --output REPORT
# Related: crates/kodstar-cli/src/mcp/host.rs, docs/development.md.

import argparse
import concurrent.futures
import contextlib
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import select
import shutil
import statistics
import subprocess
import tempfile
import threading
import time


@contextlib.contextmanager
def session(binary, root, env):
    child = subprocess.Popen([binary, "--verbose", "false", "serve", "--root", root],
                             cwd=root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             bufsize=0)
    try:
        exchange(child, -1, "initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                                           "clientInfo": {"name": "benchmark", "version": "1"}})
        child.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
        yield child
    finally:
        child.stdin.close()
        try:
            code = child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()
            raise
        finally:
            child.stdout.close()
        if code:
            raise RuntimeError(f"stdio server exited with {code}")


def exchange(child, number, method, params):
    msg = {"jsonrpc": "2.0", "id": number, "method": method, "params": params}
    child.stdin.write(json.dumps(msg).encode() + b"\n")
    body = bytearray()
    end = time.monotonic() + 30
    while not body.endswith(b"\n"):
        if not select.select([child.stdout], [], [], max(0, end - time.monotonic()))[0]:
            raise TimeoutError("MCP timeout")
        data = os.read(child.stdout.fileno(), 65536)
        if not data or len(body) + len(data) > 1024 * 1024:
            raise RuntimeError("invalid MCP frame")
        body.extend(data)
    reply = json.loads(body)
    if reply.get("id") != number or "error" in reply or reply["result"].get("isError"):
        raise RuntimeError(f"failed MCP {method}")
    return reply["result"]


def query(child, number, refresh):
    result = exchange(child, number, "tools/call", {"name": "search", "arguments": {
        "action": "inspect", "params": {"file": "main.rs", "refresh": refresh},
    }})["structuredContent"]
    if not result["complete"] or [r["name"] for r in result["results"]] != ["target"]:
        raise ValueError("expected one complete definition")
    return hashlib.sha256(json.dumps(result, sort_keys=True).encode()).hexdigest()


def sample(binary, clients, count, refresh, temp):
    root, home = temp / "project", temp / "home"
    root.mkdir()
    home.mkdir()
    env = dict(os.environ, HOME=str(home), TMPDIR=str(temp))
    (root / "main.rs").write_text("pub fn target() -> u32 { 42 }\n")
    for index in range(50):
        (root / f"module{index}.rs").write_text(f"pub fn call{index}() {{}}\n")
    start = time.monotonic()
    subprocess.run([binary, "--verbose", "false", "init", "--yes"], env=env, cwd=root,
                   stdout=subprocess.DEVNULL, check=True, timeout=60)
    init_ms = (time.monotonic() - start) * 1000
    gate = threading.Barrier(clients, timeout=20)

    def work(child, number):
        reference = query(child, 0, refresh)
        gate.wait()
        began = time.monotonic()
        times = []
        for i in range(number, count, clients):
            now = time.monotonic()
            actual = query(child, i + 1, refresh)
            times.append((time.monotonic() - now) * 1000)
            if actual != reference:
                raise ValueError("query changed during the same benchmark")
        return times, began, time.monotonic(), reference

    with contextlib.ExitStack() as stack:
        servers = [stack.enter_context(session(binary, root, env)) for _ in range(clients)]
        with concurrent.futures.ThreadPoolExecutor(max_workers=clients) as pool:
            results = list(pool.map(work, servers, range(clients)))
        # Sample while all sessions are still alive, outside the timed portion.
        pids = ",".join(str(child.pid) for child in servers)
        rss = subprocess.check_output(["ps", "-o", "rss=", "-p", pids], text=True)
        sizes = [int(n) for n in rss.split()]
        if len(sizes) != clients:
            raise RuntimeError("missing server memory sample")
        wal = sum(path.stat().st_size for path in temp.rglob("*-wal"))
    elapsed = max(row[2] for row in results) - min(row[1] for row in results)
    times = sorted(value for row in results for value in row[0])
    if len(set(row[3] for row in results)) != 1:
        raise ValueError("clients disagree")
    return dict(p50_ms=statistics.median(times), p95_ms=times[math.ceil(.95*count)-1],
                requests_per_second=count/elapsed, init_ms=init_ms, requests=count,
                digest=results[0][3], samples_ms=times, rss_after_kib=sizes, wal_after_bytes=wal)


def main():
    parser = argparse.ArgumentParser()
    for arg in ("baseline", "candidate", "output"):
        parser.add_argument("--" + arg, required=True, type=Path)
    parser.add_argument("--requests", type=int, default=100)
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--refresh", choices=["none", "metadata"], default="none")
    args = parser.parse_args()
    if not 16 <= args.requests <= 10000 or not 1 <= args.repeats <= 20:
        parser.error("expected 16..10000 requests and 1..20 repeats")
    binaries = [args.baseline.resolve(), args.candidate.resolve()]
    report = dict(platform=platform.platform(), refresh=args.refresh, runs=[], sha256=[])
    for binary in binaries:
        with binary.open("rb") as stream:
            report["sha256"].append(hashlib.file_digest(stream, "sha256").hexdigest())
    for clients in [1, 2, 4, 8, 16]:
        for repeat in range(args.repeats):
            pair = {}
            with tempfile.TemporaryDirectory(prefix="kodstar-throughput-") as temp:
                for index in [repeat % 2, 1 - repeat % 2]:
                    # Package identity includes the canonical root. Reuse its path with fresh storage.
                    run = Path(temp) / "run"
                    run.mkdir()
                    pair[["baseline", "candidate"][index]] = sample(
                        binaries[index], clients, args.requests, args.refresh, run)
                    shutil.rmtree(run)
            if pair["baseline"]["digest"] != pair["candidate"]["digest"]:
                raise ValueError("baseline and candidate disagree")
            report["runs"].append(dict(clients=clients, repeat=repeat, **pair))
            args.output.write_text(json.dumps(report) + "\n")


if __name__ == "__main__":
    main()
