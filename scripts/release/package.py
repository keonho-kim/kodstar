# Purpose: Package and exercise a distributable KodStar binary on its own platform.
# Pattern: Release Check.
# Usage: python3 -B scripts/release/package.py BINARY ARCHIVE.
# Related: .github/workflows/release.yml, install.sh, scripts/checks/mcp.py, scripts/checks/mcp_management.py.

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts/checks"))
import mcp_management


FIXTURE = """\
#include <stddef.h>
int pick(int value) { return value; }
double pick(double value) { return value; }
int caller() { return pick(1); }
"""


def run(command, cwd, env):
    result = subprocess.run(command, cwd=cwd, env=env, text=True, capture_output=True, timeout=60)
    if result.returncode:
        raise RuntimeError(f"{Path(command[0]).name} {command[1]} exited {result.returncode}\n{result.stderr}")
    return result.stdout


def verify(distribution, temporary):
    home, project = temporary / "home", temporary / "project"
    scratch, management = temporary / "scratch", temporary / "management"
    for directory in (home, project, scratch, management):
        directory.mkdir()
    env = dict(
        PATH=os.environ["PATH"],
        HOME=str(home),
        SHELL="/bin/sh",
        ZDOTDIR=str(home),
        XDG_CONFIG_HOME=str(home / ".config"),
        TMPDIR=str(scratch),
    )
    run([str(distribution / "install.sh"), "--binary", str(distribution / "kodstar")], project, env)
    installed = home / ".local/bin/kodstar"
    if not (home / ".kodstar/install.json").is_file():
        raise RuntimeError("Installation receipt is missing")
    if sys.platform == "darwin":
        # Exported weak definitions make dyld coalesce native symbols at every launch.
        header = run(["/usr/bin/otool", "-hv", str(installed)], project, env)
        if "WEAK_DEFINES" in header.split():
            raise RuntimeError("macOS executable exports weak definitions")
    version = run([str(installed), "--version"], project, env).strip()

    (project / "main.cpp").write_text(FIXTURE, encoding="utf-8")
    command = [str(installed), "--verbose", "false"]
    report = json.loads(run([*command, "init", "--yes", "--format", "json"], project, env))
    if not report["complete"]:
        raise RuntimeError("Initial fixture analysis was incomplete")
    relations = json.loads(
        run([*command, "search", "inspect", "main.cpp", "caller", "--view", "explain", "--no-refresh", "--format", "json"], project, env)
    )
    if not relations["complete"] or not any(
        row.get("relation") == "calls"
        and (row.get("target") or {}).get("name") == "pick"
        and ":int)" in row["target"]["signature"]
        for row in relations["results"]
    ):
        raise RuntimeError("Packaged binary did not resolve the integer overload")
    # Exercise the installed binary with a separate, disposable MCP project.
    subprocess.run([sys.executable, "-B", ROOT / "scripts/checks/mcp.py", installed],
                   env=env, cwd=project, timeout=90, check=True)
    # Run last: this test removes the disposable installation. The C++ fixture
    # already supplies the independent second project for cross-project checks.
    mcp_management.check(installed, management, home, env)
    if ((project / ".kodstar/index.sqlite").exists()
            or not (project / ".kodstar/project.json").is_file()
            or (project / "main.cpp").read_text() != FIXTURE):
        raise RuntimeError("Cache cleanup changed the C++ project")
    print(f"Verified {version}: packaged installation and C++ overload lookup passed.")


def main():
    parser = argparse.ArgumentParser(description="Verify and package a KodStar release binary.")
    parser.add_argument("binary", type=Path)
    parser.add_argument("archive", type=Path)
    arguments = parser.parse_args()
    binary = arguments.binary.resolve(strict=True)
    archive = arguments.archive.absolute()
    if archive.exists() or archive.is_symlink():
        raise FileExistsError(archive)
    archive.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(dir=archive.parent, prefix=".kodstar-release-") as name:
        temporary = Path(name)
        candidate = temporary / "package.tar.gz"
        with tarfile.open(candidate, "x:gz", compresslevel=5) as package:
            package.add(ROOT / "LICENSES", arcname="LICENSES")
            package.add(ROOT / "install.sh", arcname="install.sh")
            package.add(binary, arcname="kodstar")
        distribution = temporary / "distribution"
        distribution.mkdir()
        run(["tar", "-xzf", str(candidate)], distribution, os.environ)
        verify(distribution, temporary)
        # Same filesystem. Publish only the verified bytes, without overwriting.
        os.link(candidate, archive)


if __name__ == "__main__":
    main()
