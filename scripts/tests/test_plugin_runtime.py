import importlib.util
import hashlib
import json
from pathlib import Path
import tempfile
import subprocess
import sys
import unittest
import zipfile


SCRIPT = Path(__file__).parents[1] / "plugin-runtime.py"
SPEC = importlib.util.spec_from_file_location("gewu_plugin_runtime", SCRIPT)
MODULE = importlib.util.module_from_spec(SPEC)
assert SPEC and SPEC.loader
SPEC.loader.exec_module(MODULE)


class PluginRuntimeTests(unittest.TestCase):
    def test_development_versions_and_ambiguous_installations_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "runtime"
            (root / "bin").mkdir(parents=True)
            (root / "bin/launch").write_text("#!/bin/sh\n")
            (root / "bin/probe").write_text("#!/bin/sh\n")
            manifest = {
                "schemaVersion": "gewu.runtime/v1", "id": "demo-runtime", "version": "1.0.0",
                "plugin": "demo", "target": {"os": "linux", "arch": "x86_64", "libc": "glibc"},
                "launcher": "bin/launch", "launcherMode": "interpreter", "probe": "bin/probe", "capabilities": [],
            }
            for index, (version, installation) in enumerate([
                ("gewu.runtime/v2", {"kind": "ready"}),
                ("gewu.runtime/v1", None),
                ("gewu.runtime/v1", {"kind": "ready", "archive": "payload/environment.tar"}),
                ("gewu.runtime/v1", {"kind": "pixi-pack", "unpacker": "tools/pixi-unpack", "environmentName": "env"}),
            ]):
                with self.subTest(version=version, installation=installation):
                    value = dict(manifest, schemaVersion=version)
                    if installation is not None:
                        value["installation"] = installation
                    (root / "runtime.json").write_text(json.dumps(value))
                    output = Path(directory) / f"invalid-{index}"
                    with self.assertRaises(ValueError):
                        MODULE.build(root, output, minimum_system_version="2.28")
                    self.assertFalse(output.exists())

    def test_runtime_archive_is_deterministic_and_preserves_modes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "runtime"
            (root / "bin").mkdir(parents=True)
            (root / "runtime.json").write_text(json.dumps({
                "schemaVersion": "gewu.runtime/v1", "id": "demo-runtime", "version": "1.0.0",
                "plugin": "demo", "target": {"os": "linux", "arch": "x86_64", "libc": "glibc"},
                "launcher": "bin/launch", "launcherMode": "interpreter", "probe": "bin/probe", "capabilities": [],
                "installation": {"kind": "ready"},
            }))
            (root / "bin/launch").write_text("#!/bin/sh\n")
            (root / "bin/probe").write_text("#!/bin/sh\n")
            (root / "bin/launch").chmod(0o755)
            (root / "bin/probe").chmod(0o755)
            first = MODULE.build(root, Path(directory) / "a", minimum_system_version="2.28")
            second = MODULE.build(root, Path(directory) / "b", minimum_system_version="2.28")
            self.assertEqual(first["runtime"]["sha256"], second["runtime"]["sha256"])
            with zipfile.ZipFile(Path(directory) / "a" / first["runtime"]["path"]) as archive:
                info = archive.getinfo("bin/probe")
                self.assertEqual((info.external_attr >> 16) & 0o777, 0o755)
                manifest_bytes = archive.read("runtime.json")
            self.assertEqual(first["manifest"]["sha256"], hashlib.sha256(manifest_bytes).hexdigest())
            self.assertEqual(first["requirements"], {"minimumGlibc": "2.28"})
            self.assertEqual(first["installedBytesUpperBound"], first["unpackedBytes"])

    def test_pixi_pack_cli_preserves_offline_payload_and_requires_a_disk_budget(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "runtime"
            for subdir in ["bin", "tools", "payload"]:
                (root / subdir).mkdir(parents=True, exist_ok=True)
            manifest = {
                "schemaVersion": "gewu.runtime/v1", "id": "demo-runtime", "version": "1.0.0", "plugin": "demo",
                "target": {"os": "linux", "arch": "x86_64", "libc": "glibc"},
                "launcher": "bin/launch", "launcherMode": "adapter", "probe": "bin/probe", "capabilities": [],
                "installation": {"kind": "pixi-pack", "archive": "payload/environment.tar", "unpacker": "tools/pixi-unpack", "environmentName": "env"},
            }
            (root / "runtime.json").write_text(json.dumps(manifest))
            for executable in ["bin/launch", "bin/probe", "tools/pixi-unpack"]:
                (root / executable).write_text("#!/bin/sh\nexit 0\n")
                (root / executable).chmod(0o755)
            payload = b"offline-environment" * 1000
            (root / "payload/environment.tar").write_bytes(payload)
            command = [sys.executable, str(SCRIPT.resolve()), "--root", str(root), "--minimum-system-version", "2.28"]
            for name, extra in [("missing", []), ("undersized", ["--installed-bytes-upper-bound", "1"])]:
                output = Path(directory) / name
                result = subprocess.run(command + ["--out", str(output)] + extra, cwd=directory, text=True, capture_output=True)
                self.assertEqual(result.returncode, 2)
                self.assertFalse(output.exists())
            output = Path(directory) / "valid"
            result = subprocess.run(command + ["--out", str(output), "--installed-bytes-upper-bound", "100000"], cwd=directory, text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            metadata = json.loads(result.stdout)
            self.assertEqual(metadata["installedBytesUpperBound"], 100000)
            self.assertEqual(metadata["requirements"], {"minimumGlibc": "2.28"})
            with zipfile.ZipFile(output / metadata["runtime"]["path"]) as archive:
                self.assertEqual(archive.read("payload/environment.tar"), payload)
                self.assertEqual(archive.getinfo("payload/environment.tar").compress_type, zipfile.ZIP_STORED)
                self.assertEqual(json.loads(archive.read("runtime.json")), manifest)


if __name__ == "__main__":
    unittest.main()
