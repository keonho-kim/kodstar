# Purpose: Verify actual terminal acceptance and refusal without modifying the user's HOME.
# Pattern: Integration Check.
# Usage: python3 scripts/checks/confirmation.py /absolute/path/to/kodstar.
# Related: crates/kodstar-cli/src/confirmation.rs, docs/development.md.

import errno
import json
import os
from pathlib import Path
import pty
import selectors
import subprocess
import sys
import tempfile
import time


def confirm(binary, root, home, answer, replace=False):
    master, slave = pty.openpty()
    process = subprocess.Popen(
        [str(binary), "init", "--format", "json"], cwd=root,
        env={**os.environ, "HOME": str(home), "ZDOTDIR": str(home)},
        stdin=slave, stderr=slave, stdout=subprocess.PIPE,
    )
    os.close(slave)
    try:
        transcript = b""
        with selectors.DefaultSelector() as selector:
            selector.register(master, selectors.EVENT_READ)
            while b"Continue? [y/N]" not in transcript:
                if not selector.select(15):
                    raise AssertionError("terminal confirmation did not arrive")
                try:
                    chunk = os.read(master, 4096)
                except OSError as error:
                    if error.errno == errno.EIO:
                        raise AssertionError("confirmation exited prematurely") from error
                    raise
                if not chunk or len(transcript) > 65536:
                    raise AssertionError("invalid confirmation transcript")
                transcript += chunk
        assert str(root.resolve()).encode() in transcript
        if replace:
            root.rename(root.with_name("original"))
            root.mkdir()
        os.write(master, answer.encode() + b"\n")
        # macOS can fill the PTY before init reaches stdout. Drain both until EOF.
        deadline = time.monotonic() + 30
        output = bytearray()
        with selectors.DefaultSelector() as selector:
            selector.register(master, selectors.EVENT_READ)
            selector.register(process.stdout, selectors.EVENT_READ)
            while selector.get_map():
                events = selector.select(max(0, deadline - time.monotonic()))
                if not events or time.monotonic() >= deadline:
                    raise TimeoutError("terminal confirmation did not complete")
                for key, _ in events:
                    try:
                        chunk = os.read(key.fd, 4096)
                    except OSError as error:
                        if key.fd != master or error.errno != errno.EIO:
                            raise
                        chunk = b""
                    if not chunk:
                        selector.unregister(key.fileobj)
                    elif key.fd != master:
                        output.extend(chunk)
                        if len(output) > 65536:
                            raise AssertionError("oversized initialization output")
        return process.wait(timeout=max(0, deadline - time.monotonic())), output
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        process.stdout.close()
        os.close(master)


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="kodstar-confirm-") as temporary:
        base = Path(temporary)
        home = base / "user's home"
        root = base / "source"
        home.mkdir()
        root.mkdir()
        (root / "main.rs").write_text("fn confirmed() {}", encoding="utf-8")
        status, output = confirm(binary, root, home, "n")
        assert status == 2 and not output
        assert not (root / ".kodstar").exists()
        assert not (home / ".kodstar").exists()
        status, output = confirm(binary, root, home, "yes", replace=True)
        assert status != 0 and not (root / ".kodstar").exists()
        root.rmdir()
        (base / "original").rename(root)
        status, output = confirm(binary, root, home, "yes")
        assert status == 0
        assert json.loads(output)["generation"] == 1
        assert (root / ".kodstar/index.sqlite").is_file()
        assert not list((home / ".kodstar").glob("*/index.sqlite"))
        env = {**os.environ, "HOME": str(home), "ZDOTDIR": str(home)}
        subprocess.run([str(binary), "manage", "uninstall", "--yes"], env=env, check=True,
                       stdout=subprocess.PIPE)
        assert not (home / ".kodstar").exists()
        assert (root / ".kodstar/index.sqlite").is_file()
        assert (root / "main.rs").read_text(encoding="utf-8") == "fn confirmed() {}"
    print("Terminal confirmation: refusal, acceptance, target and cleanup passed.")


if __name__ == "__main__":
    main()
