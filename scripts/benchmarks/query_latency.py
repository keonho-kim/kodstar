# Purpose: Compare fresh one-shot CLI latency and 16-client stored reads on identical inputs.
# Pattern: Benchmark Driver.
# Usage: python3 -B scripts/benchmarks/query_latency.py --baseline BIN --candidate BIN --output FILE
# Related: scripts/benchmarks/analysis.py, scripts/benchmarks/concurrency.py, docs/development.md.

import argparse
import hashlib
import itertools
import json
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import tempfile
import time

from analysis import binary_digest, prepare_mutations, read_export
from concurrency import sample
from storage import isolated_store


def cli(binary, root, env, common, wrapped):
    # Keep the macOS time wrapper used in the original CLI comparison.
    prefix = ["/usr/bin/time", "-l"] if wrapped else []
    start = time.perf_counter_ns()
    process = subprocess.run([*prefix, binary, "search", "inspect", "src/api.rs", "--all", *common],
                             cwd=root, env=env, capture_output=True, check=True, timeout=60)
    times = {"wall": (time.perf_counter_ns() - start) / 1e6}
    data = read_export(process.stdout)
    if not data["complete"] or data["truncated"] or data["freshness"] != "metadata_checked":
        raise RuntimeError("expected a complete metadata-checked response")
    fields = ("coverage", "generation", "freshness", "results", "complete", "result_count",
              "visited_count", "unresolved_count", "truncated", "reasons")
    digest = hashlib.sha256(json.dumps([data[k] for k in fields], sort_keys=True).encode())
    units = {"s": 1000, "ms": 1, "µs": .001, "ns": .000001}
    for phase in ("prepare", "analysis", "synchronize", "query", "command"):
        match = re.search(r"(?: |:)" + phase + r"(?:\{[^}]+\})?: close time.busy=([0-9.]+)(\S+)",
                          process.stderr.decode())
        if not match:
            raise RuntimeError(f"missing {phase} timing")
        times[phase] = float(match[1]) * units[match[2]]
    # This also includes the caller, process teardown and (when used) the wrapper.
    times["outside_command"] = times["wall"] - times["command"]
    return digest.hexdigest(), times


def fresh(binaries, order, count):
    with tempfile.TemporaryDirectory(prefix="kodstar-cli-") as name:
        root = Path(name) / "project"
        source = root / "src"
        source.mkdir(parents=True)
        (source / "api.rs").write_text("pub fn one() -> u32 { 42 }\npub fn caller() -> u32 { one() }\n")
        for index in range(50):
            (source / f"module{index}.rs").write_text(f"pub fn call{index}() {{}}\n")
        prepare_mutations(root)
        common = ["--root", root, "--jobs", "1", "--memory-budget", "128MiB", "--format", "jsonl", "--verbose", "true"]
        # Keep identities stable while each build owns its own cache format.
        environments = {}
        for label, binary in binaries.items():
            home = Path(name) / label
            home.mkdir()
            environments[label] = dict(os.environ, HOME=str(home), TMPDIR=name)
            with isolated_store(root, home):
                subprocess.run([binary, "init", "--yes", *common], cwd=root, env=environments[label],
                               capture_output=True, check=True, timeout=60)
        mac = platform.system() == "Darwin"
        runs = {"runs_ms": []}
        if mac:
            runs["direct_ms"] = []
        reference = None
        for i in range(-1, count):
            # Preserve runs_ms for comparisons with older reports. Alternate
            # launch modes independently of the order of the binaries.
            modes = list(runs)
            if (i // len(order)) % 2:
                modes.reverse()
            for mode in modes:
                pair = {}
                for label in order[i % len(order)]:
                    with isolated_store(root, Path(name) / label):
                        digest, pair[label] = cli(binaries[label], root, environments[label], common,
                                                  wrapped=mac and mode == "runs_ms")
                    if reference is None:
                        reference = digest
                    if digest != reference:
                        raise RuntimeError("fresh CLI results differ")
                if i >= 0:
                    runs[mode].append(pair)
        return {"digest": reference, **runs}



def stored(binaries, order, repeats, count):
    runs = []
    for i in range(repeats):
        with tempfile.TemporaryDirectory(prefix="kodstar-stored-") as name:
            pair = {}
            for label in order[i % len(order)]:
                root = Path(name) / "run"
                root.mkdir()
                pair[label] = sample(binaries[label], 16, count, "none", root)
                shutil.rmtree(root)
            if len({result["digest"] for result in pair.values()}) != 1:
                raise RuntimeError("stored results differ")
            runs.append(pair)
    return runs


def main():
    parser = argparse.ArgumentParser()
    for name in ("baseline", "candidate", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--reference", type=Path, help="optional earlier release")
    parser.add_argument("--repeats", type=int, default=12, help="multiple of six, 6..30")
    args = parser.parse_args()
    if not 6 <= args.repeats <= 30 or args.repeats % 6:
        parser.error("repeats must be a multiple of six from 6 to 30")
    binaries = {label: getattr(args, label).resolve(strict=True)
                for label in ("baseline", "candidate", "reference") if getattr(args, label)}
    order = list(itertools.permutations(binaries))
    report = {"platform": platform.platform(), "order": order,
              "sha256": {key: binary_digest(path) for key, path in binaries.items()}}
    report["cli"] = fresh(binaries, order, 6 * args.repeats)
    for count in (100, 512):
        report[str(count)] = stored(binaries, order, args.repeats, count)
    args.output.write_text(json.dumps(report) + "\n")
    for label in binaries:
        timings = report["cli"]
        direct = timings.get("direct_ms", timings["runs_ms"])
        timing = statistics.median(pair[label]["wall"] for pair in direct)
        other = statistics.median(pair[label]["outside_command"] for pair in direct)
        rate = [statistics.median(pair[label]["requests_per_second"] for pair in report[str(n)])
                for n in (100, 512)]
        print(f"{label}  direct CLI {timing:.3f} ms  outside command {other:.3f} ms"
              f"  16 sessions {rate[0]:.1f} / {rate[1]:.1f} req/s")


if __name__ == "__main__":
    main()
