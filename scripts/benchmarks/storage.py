# Purpose: Measure quiescent benchmark stores without retaining source contents.
# Pattern: Measurement Adapter.
# Usage: analysis.py records disk and SQLite statistics after each owned child exits.
# Related: scripts/benchmarks/analysis.py, docs/development.md.

from contextlib import closing
import hashlib
import os
from pathlib import Path
import stat
import sqlite3


def footprint(directory):
    logical = allocated = 0
    if directory.exists():
        for path in directory.rglob("*"):
            if path.is_file() and not path.is_symlink():
                metadata = path.stat()
                logical += metadata.st_size
                allocated += metadata.st_blocks * 512
    return logical, allocated


def database_stats(path):
    wal = path.with_name(path.name + "-wal")
    if wal.exists() and wal.stat().st_size:
        raise RuntimeError("pending WAL in an owned benchmark store; measurement refused")
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro&immutable=1", uri=True)) as database:
        database.execute("PRAGMA cache_size=-1024")
        database.execute("PRAGMA temp_store=FILE")
        page_size = database.execute("PRAGMA page_size").fetchone()[0]
        pages = database.execute("PRAGMA page_count").fetchone()[0]
        free = database.execute("PRAGMA freelist_count").fetchone()[0]
        result = {"page_bytes": page_size, "pages": pages, "free_pages": free,
                  "live_page_bytes": (pages - free) * page_size}
        try:
            result["table_bytes"] = dict(database.execute(
                "SELECT name,sum(pgsize) FROM dbstat GROUP BY name ORDER BY name"))
        except sqlite3.OperationalError as error:
            if "no such table: dbstat" not in str(error):
                raise
            result["table_bytes"] = None
        return result


def measure_storage(home):
    cache = home / ".kodstar"
    logical, allocated = footprint(cache)
    databases = {str(path.relative_to(cache)): database_stats(path)
                 for path in sorted(cache.rglob("*.sqlite")) if not path.is_symlink()}
    return {"cache_bytes": logical, "cache_allocated_bytes": allocated, "storage": databases}


def source_results(project):
    """Hash isolated input files in order, without following links or reading tool state."""
    digest = hashlib.sha256()

    def fail(error):
        raise error

    for root, directories, filenames in os.walk(project, onerror=fail):
        folder = Path(root)
        directories[:] = sorted(name for name in directories if name not in (".git", ".kodstar"))
        links = [name for name in directories if (folder / name).is_symlink()]
        for name in sorted(filenames + links):
            if name in (".git", ".kodstar"):
                continue
            path = folder / name
            relative = os.fsencode(path.relative_to(project))
            info = path.lstat()
            digest.update(len(relative).to_bytes(8, "little"))
            digest.update(relative)
            digest.update(info.st_mode.to_bytes(4, "little"))
            if stat.S_ISLNK(info.st_mode):
                target = os.fsencode(os.readlink(path))
                digest.update(len(target).to_bytes(8, "little"))
                digest.update(target)
            elif stat.S_ISREG(info.st_mode):
                digest.update(info.st_size.to_bytes(8, "little"))
                with path.open("rb") as stream:
                    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                        digest.update(chunk)
            else:
                raise RuntimeError("unsupported benchmark file type")
    return {"source_tree_sha256": digest.hexdigest()}
