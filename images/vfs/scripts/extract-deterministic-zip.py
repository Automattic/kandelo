"""Extract a Kandelo package ZIP, preserving Unix executable modes and links."""

import argparse
import os
import shutil
import stat
from pathlib import Path
from zipfile import ZipFile


def extract(archive_path: str, destination: str, *, keep_existing: bool) -> None:
    root = Path(destination).resolve()
    root.mkdir(parents=True, exist_ok=True)
    with ZipFile(archive_path) as archive:
        entries = []
        kinds = {}
        for entry in archive.infolist():
            parts = entry.filename.removesuffix("/").split("/")
            if any(part in ("", ".", "..") or "\\" in part for part in parts):
                raise ValueError(f"invalid package ZIP path: {entry.filename!r}")
            relative = Path(*parts)
            mode = entry.external_attr >> 16
            kind = stat.S_IFDIR if entry.is_dir() else stat.S_IFMT(mode) or stat.S_IFREG
            if relative in kinds or kind not in (stat.S_IFDIR, stat.S_IFREG, stat.S_IFLNK):
                raise ValueError(f"duplicate or unsupported ZIP entry: {entry.filename!r}")
            kinds[relative] = kind
            entries.append((entry, relative, mode, kind))
        for entry, relative, mode, kind in entries:
            for parent in relative.parents:
                if (root / parent).is_symlink() or kinds.get(parent, stat.S_IFDIR) != stat.S_IFDIR:
                    raise ValueError(f"ZIP entry has a non-directory parent: {entry.filename!r}")
            target = root / relative
            if kind == stat.S_IFDIR:
                if target.is_symlink():
                    raise ValueError(f"ZIP directory overlaps a symlink: {entry.filename!r}")
                target.mkdir(parents=True, exist_ok=True)
                continue
            if keep_existing and (target.exists() or target.is_symlink()):
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            target.unlink(missing_ok=True)
            if kind == stat.S_IFLNK:
                target.symlink_to(os.fsdecode(archive.read(entry)))
            else:
                with archive.open(entry) as source, target.open("xb") as output:
                    shutil.copyfileobj(source, output)
                target.chmod(stat.S_IMODE(mode) or 0o644)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive")
    parser.add_argument("destination")
    parser.add_argument("--keep-existing", action="store_true")
    args = parser.parse_args()
    extract(args.archive, args.destination, keep_existing=args.keep_existing)
