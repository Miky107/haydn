#!/usr/bin/env python3
"""Pack a directory into a reproducible .tar.gz.

    python3 scripts/release/pack.py SOURCE_DIR ARCHIVE [--prefix NAME]

Entries are sorted, owned by 0:0, dated at SOURCE_DATE_EPOCH (default 0), and
keep only the executable bit, so the same tree always gives the same bytes.
With --prefix every entry sits under NAME/.
"""

import argparse
import gzip
import io
import os
from pathlib import Path
import sys
import tarfile


def entries(root):
    for path in sorted(root.rglob("*"), key=lambda p: p.relative_to(root).as_posix()):
        if path.is_symlink():
            raise ValueError(f"refusing to pack a symlink: {path}")
        yield path


def pack(source, archive, prefix, mtime):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.PAX_FORMAT) as tar:
        for path in entries(source):
            name = path.relative_to(source).as_posix()
            info = tar.gettarinfo(str(path), f"{prefix}/{name}" if prefix else name)
            info.uid = info.gid = 0
            info.uname = info.gname = ""
            info.mtime = mtime
            executable = path.is_dir() or os.access(path, os.X_OK)
            info.mode = 0o755 if executable else 0o644
            if path.is_file():
                with path.open("rb") as handle:
                    tar.addfile(info, handle)
            else:
                tar.addfile(info)
    with archive.open("wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=mtime, compresslevel=9) as out:
            out.write(buffer.getvalue())


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("source")
    parser.add_argument("archive")
    parser.add_argument("--prefix", default="")
    args = parser.parse_args()
    mtime = int(os.environ.get("SOURCE_DATE_EPOCH", "0"))
    pack(Path(args.source), Path(args.archive), args.prefix, mtime)
    print(args.archive)


if __name__ == "__main__":
    try:
        main()
    except ValueError as error:
        print(error, file=sys.stderr)
        sys.exit(1)
