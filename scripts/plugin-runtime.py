#!/usr/bin/env python3
"""Pack a deterministic GeWu packed-runtime archive from a prepared tree."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import zipfile
import shutil
from jsonschema import Draft202012Validator, ValidationError


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def build(root: Path, output: Path, profile: str = "core", *,
          minimum_system_version: str | None = None,
          installed_bytes_upper_bound: int | None = None) -> dict:
    root = root.resolve()
    output = output.resolve()
    manifest_path = root / "runtime.json"
    if not manifest_path.is_file():
        raise ValueError("runtime tree has no runtime.json")
    manifest = json.loads(manifest_path.read_text())
    schema = Path(__file__).resolve().parents[1] / "gewu-protocol/schema/runtime.v1.schema.json"
    try:
        Draft202012Validator(json.loads(schema.read_text())).validate(manifest)
    except ValidationError as error:
        location = "/" + "/".join(map(str, error.absolute_path))
        raise ValueError(f"invalid runtime.json at {location}") from error
    if profile not in ("core", "pdf", "tex"):
        raise ValueError("unsupported runtime profile")
    if not re.fullmatch(r"[0-9]+\.[0-9]+(?:\.[0-9]+)?", minimum_system_version or ""):
        raise ValueError("minimum system version must be MAJOR.MINOR or MAJOR.MINOR.PATCH")
    installation = manifest["installation"]
    inputs = [manifest["launcher"], manifest["probe"]]
    if installation["kind"] == "pixi-pack":
        inputs += [installation["unpacker"], installation["archive"]]
        if installed_bytes_upper_bound is None:
            raise ValueError("pixi-pack requires --installed-bytes-upper-bound")
    for name in inputs:
        path = root / name
        if PurePosixPath(name).is_absolute() or ".." in PurePosixPath(name).parts or path.is_symlink() or not path.is_file() or not path.resolve().is_relative_to(root):
            raise ValueError(f"runtime input must be a contained regular file: {name}")
    if output.exists():
        raise ValueError(f"output already exists: {output}")
    files = sorted(path for path in root.rglob("*") if path.is_file())
    for path in files:
        if path.is_symlink():
            raise ValueError(f"runtime contains a symlink: {path}")
    unpacked_bytes = sum(path.stat().st_size for path in files)
    budget = installed_bytes_upper_bound if installed_bytes_upper_bound is not None else unpacked_bytes
    if isinstance(budget, bool) or not isinstance(budget, int) or budget < unpacked_bytes:
        raise ValueError("installed byte budget must cover the unpacked runtime")
    output.mkdir(parents=True)
    archive_path = output / f"{manifest['plugin']}-{manifest['version']}.runtime.zip"
    entries: list[dict[str, object]] = []
    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for path in files:
            name = PurePosixPath(path.relative_to(root).as_posix())
            info = zipfile.ZipInfo(name.as_posix(), date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = (zipfile.ZIP_STORED
                                  if (manifest.get("installation") or {}).get("archive") == name.as_posix()
                                  else zipfile.ZIP_DEFLATED)
            info.create_system = 3
            info.external_attr = ((path.stat().st_mode & 0o777) | 0o100000) << 16
            with path.open("rb") as source, archive.open(info, "w", force_zip64=True) as destination:
                shutil.copyfileobj(source, destination)
            entries.append({"path": name.as_posix(), "sha256": sha256(path), "bytes": path.stat().st_size})
    metadata = {
        "schemaVersion": "gewu.runtime-artifact/v1",
        "plugin": manifest["plugin"],
        "version": manifest["version"],
        "id": manifest["id"],
        "target": manifest["target"],
        "profile": profile,
        "requirements": {"minimumGlibc" if manifest["target"]["os"] == "linux" else "minimumOsVersion": minimum_system_version},
        "unpackedBytes": unpacked_bytes,
        "installedBytesUpperBound": budget,
        "files": entries,
        "runtime": {"path": archive_path.name, "sha256": sha256(archive_path), "bytes": archive_path.stat().st_size},
        "manifest": {"sha256": sha256(manifest_path), "bytes": manifest_path.stat().st_size},
    }
    (output / f"{manifest['plugin']}-{manifest['version']}.runtime.json").write_text(json.dumps(metadata, sort_keys=True, indent=2) + "\n")
    return metadata


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--profile", choices=("core", "pdf", "tex"), default="core")
    parser.add_argument("--minimum-system-version", required=True, help="minimum tested glibc (Linux) or macOS version")
    parser.add_argument("--installed-bytes-upper-bound", type=int, help="final disk budget; required for pixi-pack")
    args = parser.parse_args()
    try:
        metadata = build(args.root, args.out, args.profile,
                         minimum_system_version=args.minimum_system_version,
                         installed_bytes_upper_bound=args.installed_bytes_upper_bound)
    except (OSError, ValueError, json.JSONDecodeError) as error:
        parser.error(str(error))
    print(json.dumps(metadata, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
