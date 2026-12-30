#!/usr/bin/env python3
"""Unit tests for `scripts/plugin-catalog.py` (run with `python3 -m unittest`).

The script is loaded by path because its filename contains a hyphen. All
fixtures live in temporary directories; nothing here builds a real crate.
"""

from __future__ import annotations

import contextlib
import hashlib
import importlib.util
import io
import json
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().with_name("plugin-catalog.py")
SPEC = importlib.util.spec_from_file_location("plugin_catalog_under_test", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
catalog = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(catalog)

BASE_URL = "https://example.test/releases/download/plugins"
WASM = b"\x00asm\x01\x00\x00\x00"


def fixed_zip(entries: list[tuple[str, bytes]]) -> bytes:
    """Independent reference for the deterministic archive metadata."""
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, data in entries:
            info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            archive.writestr(info, data)
    return buffer.getvalue()


CORE_TOML = """\
id = "core"
name = "AI Shop Core"
version = "0.1.0"
abi = 1
host_min = "0.1.0"
"""

PLAIN_PLUGIN_TOML = """\
id = "hello-tool"
name = "Hello Tool"
version = "0.1.0"

[provides]
hello = "Greets"

[requires]
http = "HTTP access"
"""

SIDECAR_PLUGIN_TOML = """\
id = "sidecar-store"
name = "Sidecar Store"
version = "0.2.0"

[provides]
storage = "Stores data"

[sidecar]
command = "storage-sidecar"
"""


class PluginCatalogTest(unittest.TestCase):
    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

        self.plugins_dir = self.root / "plugin-pack"
        self._write_plugin("hello-tool", PLAIN_PLUGIN_TOML)
        self._write_plugin("sidecar-store", SIDECAR_PLUGIN_TOML)

        self.ui_dir = self.root / "ui"
        self.ui_dir.mkdir()
        (self.ui_dir / "index.html").write_text(
            "<!doctype html><title>ui</title>\n", encoding="utf-8"
        )
        (self.ui_dir / "app.js").write_text("export {};\n", encoding="utf-8")
        (self.ui_dir / "theme.json").write_text(
            '{"version": "1.2.3"}\n', encoding="utf-8"
        )

        self.core_dir = self.root / "core-pack"
        self._write_core()

    def _write_plugin(
        self, plugin_id: str, manifest: str, wasm: bytes = WASM
    ) -> Path:
        plugin_dir = self.plugins_dir / plugin_id
        plugin_dir.mkdir(parents=True)
        (plugin_dir / "plugin.toml").write_text(manifest, encoding="utf-8")
        (plugin_dir / "plugin.wasm").write_bytes(wasm)
        return plugin_dir

    def _write_core(
        self,
        manifest: str | None = CORE_TOML,
        wasm: bytes | None = WASM,
        core_dir: Path | None = None,
    ) -> Path:
        core_dir = core_dir or self.core_dir
        core_dir.mkdir(parents=True, exist_ok=True)
        toml_path = core_dir / "core.toml"
        wasm_path = core_dir / "core.wasm"
        if manifest is None:
            toml_path.unlink(missing_ok=True)
        else:
            toml_path.write_text(manifest, encoding="utf-8")
        if wasm is None:
            wasm_path.unlink(missing_ok=True)
        else:
            wasm_path.write_bytes(wasm)
        return core_dir

    def _package(
        self,
        out_name: str = "dist",
        *,
        ui: bool = False,
        core: bool = False,
        channel: str | None = None,
    ) -> Path:
        out_dir = self.root / out_name
        with contextlib.redirect_stdout(io.StringIO()):
            catalog.package(
                self.plugins_dir,
                out_dir,
                BASE_URL,
                ui_dir=self.ui_dir if ui else None,
                core_pack=self.core_dir if core else None,
                **({} if channel is None else {"channel": channel}),
            )
        return out_dir

    @staticmethod
    def _read_json(path: Path) -> dict:
        return json.loads(path.read_text(encoding="utf-8"))

    def test_core_manifest_is_validated_and_parsed(self) -> None:
        manifest = catalog.read_core_manifest(self.core_dir)
        self.assertEqual(manifest["id"], "core")
        self.assertEqual(manifest["name"], "AI Shop Core")
        self.assertEqual(manifest["version"], "0.1.0")
        self.assertEqual(manifest["abi"], 1)
        self.assertEqual(manifest["host_min"], "0.1.0")

    def test_core_zip_is_deterministic_and_has_exactly_two_root_entries(self) -> None:
        first = catalog.zip_core(self.core_dir)
        second = catalog.zip_core(self.core_dir)
        self.assertEqual(first, second)

        expected = fixed_zip(
            [
                ("core.toml", (self.core_dir / "core.toml").read_bytes()),
                ("core.wasm", (self.core_dir / "core.wasm").read_bytes()),
            ]
        )
        self.assertEqual(first, expected)

        with zipfile.ZipFile(io.BytesIO(first)) as archive:
            self.assertEqual(archive.namelist(), ["core.toml", "core.wasm"])
            self.assertEqual(
                archive.read("core.toml"),
                (self.core_dir / "core.toml").read_bytes(),
            )
            self.assertEqual(
                archive.read("core.wasm"),
                (self.core_dir / "core.wasm").read_bytes(),
            )
            for info in archive.infolist():
                self.assertEqual(info.date_time, (1980, 1, 1, 0, 0, 0))
                self.assertEqual(info.compress_type, zipfile.ZIP_DEFLATED)

    def test_plugin_and_ui_zip_bytes_are_unchanged(self) -> None:
        plugin_dir = self.plugins_dir / "hello-tool"
        self.assertEqual(
            catalog.zip_bundle(plugin_dir),
            fixed_zip(
                [
                    ("plugin.toml", (plugin_dir / "plugin.toml").read_bytes()),
                    ("plugin.wasm", (plugin_dir / "plugin.wasm").read_bytes()),
                ]
            ),
        )

        self.assertEqual(
            catalog.zip_ui(self.ui_dir, "1.2.3"),
            fixed_zip(
                [
                    ("app.js", (self.ui_dir / "app.js").read_bytes()),
                    ("index.html", (self.ui_dir / "index.html").read_bytes()),
                    ("theme.json", (self.ui_dir / "theme.json").read_bytes()),
                    ("version", b"1.2.3\n"),
                ]
            ),
        )

    def test_catalog_v2_with_core_and_ui(self) -> None:
        out_dir = self._package("dist-both", ui=True, core=True, channel="dev")
        text = (out_dir / "catalog-v2.json").read_text(encoding="utf-8")
        v2 = json.loads(text)
        self.assertEqual(list(v2.keys()), ["schema", "channel", "packages"])
        self.assertEqual(v2["schema"], 2)
        self.assertEqual(v2["channel"], "dev")

        packages = v2["packages"]
        self.assertEqual(
            [(package["kind"], package["id"]) for package in packages],
            [
                ("core", "core"),
                ("ui", "ui"),
                ("plugin", "hello-tool"),
            ],
        )
        for package in packages:
            self.assertEqual(package["channel"], "dev")

        core_zip = (out_dir / "core.zip").read_bytes()
        self.assertEqual(
            packages[0],
            {
                "kind": "core",
                "channel": "dev",
                "id": "core",
                "name": "AI Shop Core",
                "version": "0.1.0",
                "roles": [],
                "requires": [],
                "runtime": "wasm",
                "abi": 1,
                "size": len(core_zip),
                "sha256": hashlib.sha256(core_zip).hexdigest(),
                "url": f"{BASE_URL}/core.zip",
            },
        )
        with zipfile.ZipFile(io.BytesIO(core_zip)) as archive:
            self.assertEqual(archive.namelist(), ["core.toml", "core.wasm"])

        ui_zip = (out_dir / "ui.zip").read_bytes()
        self.assertEqual(
            packages[1],
            {
                "kind": "ui",
                "channel": "dev",
                "id": "ui",
                "name": "Default UI",
                "version": "1.2.3",
                "roles": [],
                "requires": [],
                "runtime": "wasm",
                "size": len(ui_zip),
                "sha256": hashlib.sha256(ui_zip).hexdigest(),
                "url": f"{BASE_URL}/ui.zip",
            },
        )

        by_id = {package["id"]: package for package in packages}
        hello_zip = (out_dir / "hello-tool.zip").read_bytes()
        self.assertEqual(
            by_id["hello-tool"],
            {
                "id": "hello-tool",
                "name": "Hello Tool",
                "version": "0.1.0",
                "roles": ["hello"],
                "requires": ["http"],
                "size": len(hello_zip),
                "sha256": hashlib.sha256(hello_zip).hexdigest(),
                "url": f"{BASE_URL}/hello-tool.zip",
                "kind": "plugin",
                "channel": "dev",
                "runtime": "wasm",
            },
        )
        self.assertNotIn("sidecar-store", by_id)
        self.assertFalse((out_dir / "sidecar-store.zip").exists())

        # A second run with identical inputs produces identical bytes.
        out_again = self._package("dist-both-2", ui=True, core=True, channel="dev")
        self.assertEqual(
            (out_dir / "core.zip").read_bytes(),
            (out_again / "core.zip").read_bytes(),
        )
        self.assertEqual(
            (out_dir / "catalog-v2.json").read_bytes(),
            (out_again / "catalog-v2.json").read_bytes(),
        )

    def test_catalog_v1_is_unchanged_and_has_no_runtime(self) -> None:
        with_options = self._package("dist-v1-with", ui=True, core=True)
        plain = self._package("dist-v1-plain")

        v1_text = (with_options / "catalog.json").read_text(encoding="utf-8")
        v1 = json.loads(v1_text)
        self.assertEqual(list(v1.keys()), ["schema", "plugins"])
        self.assertEqual(v1["schema"], 1)
        self.assertEqual(
            [entry["id"] for entry in v1["plugins"]],
            ["hello-tool"],
        )
        for entry in v1["plugins"]:
            self.assertEqual(
                list(entry.keys()),
                [
                    "id",
                    "name",
                    "version",
                    "roles",
                    "requires",
                    "size",
                    "sha256",
                    "url",
                ],
            )
        self.assertNotIn("runtime", v1_text)
        self.assertNotIn("kind", v1_text)
        self.assertNotIn("abi", v1_text)
        self.assertEqual(
            v1_text,
            json.dumps(v1, ensure_ascii=False, indent=2) + "\n",
        )

        # Adding ui/core to the invocation does not change catalog.json v1.
        self.assertEqual(
            (with_options / "catalog.json").read_bytes(),
            (plain / "catalog.json").read_bytes(),
        )
        # Without --ui-dir and --core-pack there is no catalog-v2.json.
        self.assertFalse((plain / "catalog-v2.json").exists())
        self.assertTrue((plain / "hello-tool.zip").is_file())
        self.assertFalse((plain / "sidecar-store.zip").exists())

    def test_ui_only_writes_v2_without_core(self) -> None:
        out_dir = self._package("dist-ui", ui=True)
        v2 = self._read_json(out_dir / "catalog-v2.json")
        self.assertEqual(v2["schema"], 2)
        self.assertEqual(v2["channel"], "stable")
        self.assertEqual(
            [package["kind"] for package in v2["packages"]],
            ["ui", "plugin"],
        )
        self.assertEqual(v2["packages"][0]["runtime"], "wasm")
        self.assertFalse((out_dir / "core.zip").exists())
        self.assertTrue((out_dir / "ui.zip").is_file())
        by_id = {package["id"]: package for package in v2["packages"]}
        self.assertEqual(by_id["hello-tool"]["runtime"], "wasm")
        self.assertNotIn("sidecar-store", by_id)
        for package in v2["packages"]:
            self.assertEqual(package["channel"], "stable")
            self.assertNotIn("abi", package)

    def test_core_only_writes_v2_without_ui(self) -> None:
        out_dir = self._package("dist-core", core=True)
        v2 = self._read_json(out_dir / "catalog-v2.json")
        self.assertEqual(v2["schema"], 2)
        self.assertEqual(v2["channel"], "stable")
        self.assertEqual(
            [package["kind"] for package in v2["packages"]],
            ["core", "plugin"],
        )
        core = v2["packages"][0]
        self.assertEqual(core["id"], "core")
        self.assertEqual(core["runtime"], "wasm")
        self.assertEqual(core["abi"], 1)
        self.assertEqual(core["url"], f"{BASE_URL}/core.zip")
        self.assertFalse((out_dir / "ui.zip").exists())
        self.assertTrue((out_dir / "core.zip").is_file())
        self.assertFalse(any(p["kind"] == "ui" for p in v2["packages"]))
        by_id = {package["id"]: package for package in v2["packages"]}
        self.assertEqual(by_id["hello-tool"]["runtime"], "wasm")
        self.assertNotIn("sidecar-store", by_id)
        for package in v2["packages"]:
            self.assertEqual(package["channel"], "stable")

    def test_bad_core_manifest_is_rejected_with_clear_error(self) -> None:
        cases = [
            ("wrong id", CORE_TOML.replace('id = "core"', 'id = "other"'), WASM, "id"),
            (
                "missing version",
                CORE_TOML.replace('version = "0.1.0"\n', ""),
                WASM,
                "version",
            ),
            (
                "missing name",
                CORE_TOML.replace('name = "AI Shop Core"\n', ""),
                WASM,
                "name",
            ),
            (
                "missing host_min",
                CORE_TOML.replace('host_min = "0.1.0"\n', ""),
                WASM,
                "host_min",
            ),
            ("zero abi", CORE_TOML.replace("abi = 1", "abi = 0"), WASM, "abi"),
            ("bool abi", CORE_TOML.replace("abi = 1", "abi = true"), WASM, "abi"),
            ("missing wasm", CORE_TOML, None, "core.wasm"),
            ("non-wasm magic", CORE_TOML, b"not a wasm module", "not a wasm module"),
            ("missing manifest", None, WASM, "core.toml"),
        ]
        for name, manifest, wasm, needle in cases:
            with self.subTest(case=name):
                self._write_core(manifest=manifest, wasm=wasm)
                stderr = io.StringIO()
                with contextlib.redirect_stderr(stderr), self.assertRaises(
                    SystemExit
                ) as raised:
                    catalog.read_core_manifest(self.core_dir)
                self.assertEqual(raised.exception.code, 1)
                self.assertIn(needle, stderr.getvalue())
        self._write_core()

    def test_bad_core_manifest_writes_no_outputs(self) -> None:
        bad_dir = self.root / "bad-core"
        self._write_core(wasm=None, core_dir=bad_dir)
        out_dir = self.root / "dist-bad"
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr), self.assertRaises(SystemExit):
            catalog.package(
                self.plugins_dir,
                out_dir,
                BASE_URL,
                ui_dir=self.ui_dir,
                core_pack=bad_dir,
            )
        self.assertIn("core.wasm", stderr.getvalue())
        self.assertFalse(out_dir.exists())

    def test_cli_accepts_core_pack_channel_and_input_aliases(self) -> None:
        for flag in ("--input", "--plugins-dir"):
            for has_core in (False, True):
                with self.subTest(flag=flag, core=has_core):
                    out_dir = self.root / f"cli-{flag.strip('-')}-{has_core}"
                    argv = [
                        "plugin-catalog.py",
                        "package",
                        flag,
                        str(self.plugins_dir),
                        "--ui-dir",
                        str(self.ui_dir),
                        "--out",
                        str(out_dir),
                        "--base-url",
                        BASE_URL,
                        "--channel",
                        "dev",
                    ]
                    if has_core:
                        argv += ["--core-pack", str(self.core_dir)]
                    stdout = io.StringIO()
                    with mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(
                        stdout
                    ):
                        catalog.main()
                    v2 = self._read_json(out_dir / "catalog-v2.json")
                    self.assertEqual(v2["channel"], "dev")
                    kinds = [package["kind"] for package in v2["packages"]]
                    expected = (
                        ["core", "ui", "plugin"]
                        if has_core
                        else ["ui", "plugin"]
                    )
                    self.assertEqual(kinds, expected)
                    for package in v2["packages"]:
                        self.assertEqual(package["channel"], "dev")
                    self.assertIn("catalog-v2.json", stdout.getvalue())


if __name__ == "__main__":
    unittest.main()
