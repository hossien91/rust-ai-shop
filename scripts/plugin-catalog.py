#!/usr/bin/env python3
"""Package built WASM plugin bundles, the core package and runtime catalogs.

CI builds every plugin for wasm32-wasip1 into `plugin-pack/<id>/`
(`plugin.toml` + `plugin.wasm`) and stages the updatable brain as
`core-pack/` (`core.toml` + `core.wasm`). This script turns each plugin
directory into a `<id>.zip` — manifest and module at the archive root, the
shape the host's installer expects — then writes `catalog.json`, the file
the Android shell fetches to offer runtime installs. Every entry pins the
archive SHA-256 so the host can verify the bytes before unpacking, and
carries the bundle's https URL so the shell installs with
`POST /plugins/install`.

Usage:
    plugin-catalog.py package --input plugin-pack --out plugin-dist \
        --base-url https://github.com/OWNER/REPO/releases/download/plugins \
        [--ui-dir ui] [--core-pack core-pack] [--channel stable]

With `--ui-dir`, the source UI tree is packed into `ui.zip` (index.html,
app.js, style.css, theme.json, vendor/... plus a generated `version` file).
With `--core-pack`, `core.toml` + `core.wasm` are packed into a deterministic
`core.zip` containing exactly those two files at the archive root. Plugins
with a `[sidecar]` table are skipped with a note on stderr: from Phase 18 the
catalogs only ship WASM plugins (Android and the server router have no
sidecar runtime). When either `--ui-dir` or `--core-pack` is given,
`catalog-v2.json` is written
with `schema: 2`, a top-level `channel`, and a `packages` array: the
`kind:"core"` entry first (when requested), then the `kind:"ui"` entry
(`id:"ui"`), then one `kind:"plugin"` entry per plugin. Every v2 package
entry repeats the `channel`, carries `runtime` (`"wasm"` for every packaged
entry), and the core entry
carries `abi`. `catalog.json` (schema 1) is still written unchanged for
older apps.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import sys
import tomllib
import zipfile
from pathlib import Path
from typing import Any

# Fixed timestamps keep a rebuild from changing the archive's digest when the
# wasm bytes themselves did not change.
ZIP_TIME = (1980, 1, 1, 0, 0, 0)


def fail(message: str) -> None:
    print(f"plugin-catalog: {message}", file=sys.stderr)
    raise SystemExit(1)


def read_manifest(plugin_dir: Path) -> dict[str, Any]:
    manifest_path = plugin_dir / "plugin.toml"
    try:
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as error:
        fail(f"cannot read {manifest_path}: {error}")
    for field in ("id", "name", "version"):
        value = manifest.get(field)
        if not isinstance(value, str) or not value:
            fail(f"{manifest_path}: missing `{field}`")
    if plugin_dir.name != manifest["id"]:
        fail(
            f"{manifest_path}: directory name `{plugin_dir.name}` "
            f"does not match plugin id `{manifest['id']}`"
        )
    for table in ("provides", "requires"):
        if table in manifest and not isinstance(manifest[table], dict):
            fail(f"{manifest_path}: `{table}` must be a table")
    return manifest


def ui_version(ui_dir: Path) -> str:
    theme_path = ui_dir / "theme.json"
    try:
        theme = json.loads(theme_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        fail(f"cannot read {theme_path}: {error}")
    version = theme.get("version")
    if not isinstance(version, str) or not version:
        fail(f"{theme_path}: missing string `version`")
    return version


def deterministic_zip(entries: list[tuple[str, bytes]]) -> bytes:
    """Write `entries` in order with fixed metadata so rebuilds are identical."""
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, data in entries:
            info = zipfile.ZipInfo(name, date_time=ZIP_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            archive.writestr(info, data)
    return buffer.getvalue()


def zip_ui(ui_dir: Path, version: str) -> bytes:
    """Pack the editable UI sources deterministically.

    Only source files are included: the live store directories (`current`,
    `candidate`, `previous`) and any generated `version` file are skipped so
    packaging a workspace that was already used at runtime never nests a UI
    inside itself.
    """
    if not ui_dir.is_dir():
        fail(f"UI directory not found: {ui_dir}")
    for required in ("index.html", "app.js"):
        if not (ui_dir / required).is_file():
            fail(f"{ui_dir}: missing required file `{required}`")
    skipped = {"current", "candidate", "previous", "version"}
    entries: list[tuple[str, bytes]] = []
    for path in sorted(ui_dir.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(ui_dir)
        if relative.parts and relative.parts[0] in skipped:
            continue
        if any(part.startswith(".") for part in relative.parts):
            continue
        entries.append((relative.as_posix(), path.read_bytes()))
    entries.append(("version", (version + "\n").encode("utf-8")))
    return deterministic_zip(entries)


def zip_bundle(plugin_dir: Path) -> bytes:
    manifest_text = (plugin_dir / "plugin.toml").read_bytes()
    wasm_path = plugin_dir / "plugin.wasm"
    try:
        wasm = wasm_path.read_bytes()
    except OSError as error:
        fail(f"cannot read {wasm_path}: {error}")
    return deterministic_zip(
        [("plugin.toml", manifest_text), ("plugin.wasm", wasm)]
    )


def read_core_manifest(core_pack: Path) -> dict[str, Any]:
    """Read and validate `core-pack/core.toml` plus the `core.wasm` magic."""
    manifest_path = core_pack / "core.toml"
    try:
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as error:
        fail(f"cannot read {manifest_path}: {error}")
    if manifest.get("id") != "core":
        fail(f"{manifest_path}: `id` must be \"core\"")
    for field in ("name", "version", "host_min"):
        value = manifest.get(field)
        if not isinstance(value, str) or not value:
            fail(f"{manifest_path}: missing `{field}`")
    abi = manifest.get("abi")
    if isinstance(abi, bool) or not isinstance(abi, int) or abi < 1:
        fail(f"{manifest_path}: `abi` must be an integer >= 1")
    wasm_path = core_pack / "core.wasm"
    try:
        with wasm_path.open("rb") as handle:
            magic = handle.read(4)
    except OSError as error:
        fail(f"cannot read {wasm_path}: {error}")
    if magic != b"\x00asm":
        fail(f"{wasm_path}: not a wasm module (missing `\\0asm` magic)")
    return manifest


def zip_core(core_pack: Path) -> bytes:
    """Pack `core.toml` + `core.wasm` at the archive root, deterministically."""
    manifest_path = core_pack / "core.toml"
    wasm_path = core_pack / "core.wasm"
    try:
        manifest_bytes = manifest_path.read_bytes()
        wasm = wasm_path.read_bytes()
    except OSError as error:
        fail(f"cannot read core package: {error}")
    return deterministic_zip(
        [("core.toml", manifest_bytes), ("core.wasm", wasm)]
    )


def package(
    input_dir: Path,
    out_dir: Path,
    base_url: str,
    ui_dir: Path | None = None,
    core_pack: Path | None = None,
    channel: str = "stable",
) -> None:
    if not input_dir.is_dir():
        fail(f"input directory not found: {input_dir}")
    plugin_dirs = sorted(path for path in input_dir.iterdir() if path.is_dir())
    if not plugin_dirs:
        fail(f"no plugin directories under {input_dir}")
    base = base_url.rstrip("/")
    if not base.startswith("https://"):
        fail(f"base url must use https:// (got `{base_url}`)")
    channel = channel.strip()
    if not channel:
        fail("channel must not be empty")
    core_manifest: dict[str, Any] | None = None
    if core_pack is not None:
        if not core_pack.is_dir():
            fail(f"core pack directory not found: {core_pack}")
        core_manifest = read_core_manifest(core_pack)

    out_dir.mkdir(parents=True, exist_ok=True)
    entries: list[dict[str, Any]] = []
    plugins: list[tuple[dict[str, Any], str]] = []
    seen: set[str] = set()
    for plugin_dir in plugin_dirs:
        manifest = read_manifest(plugin_dir)
        plugin_id = manifest["id"]
        if isinstance(manifest.get("sidecar"), dict):
            print(
                f"plugin-catalog: skipping sidecar plugin `{plugin_id}` "
                "(only WASM plugins are packaged)",
                file=sys.stderr,
            )
            continue
        if plugin_id in seen:
            fail(f"duplicate plugin id `{plugin_id}`")
        seen.add(plugin_id)
        archive = zip_bundle(plugin_dir)
        (out_dir / f"{plugin_id}.zip").write_bytes(archive)
        entry = {
            "id": plugin_id,
            "name": manifest["name"],
            "version": manifest["version"],
            "roles": sorted(manifest.get("provides", {}).keys()),
            "requires": sorted(manifest.get("requires", {}).keys()),
            "size": len(archive),
            "sha256": hashlib.sha256(archive).hexdigest(),
            "url": f"{base}/{plugin_id}.zip",
        }
        runtime = "wasm"
        entries.append(entry)
        plugins.append((entry, runtime))

    catalog = {"schema": 1, "plugins": entries}
    (out_dir / "catalog.json").write_text(
        json.dumps(catalog, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(f"packed {len(entries)} plugin(s) into {out_dir}")
    for entry in entries:
        print(
            f"  {entry['id']} v{entry['version']} ({entry['size']} bytes, "
            f"sha256 {entry['sha256']})"
        )

    core_entry: dict[str, Any] | None = None
    if core_pack is not None and core_manifest is not None:
        core_archive = zip_core(core_pack)
        (out_dir / "core.zip").write_bytes(core_archive)
        core_entry = {
            "kind": "core",
            "channel": channel,
            "id": "core",
            "name": core_manifest["name"],
            "version": core_manifest["version"],
            "roles": [],
            "requires": [],
            "runtime": "wasm",
            "abi": core_manifest["abi"],
            "size": len(core_archive),
            "sha256": hashlib.sha256(core_archive).hexdigest(),
            "url": f"{base}/core.zip",
        }
        print(
            f"packed core v{core_entry['version']} (abi {core_entry['abi']}, "
            f"{core_entry['size']} bytes, sha256 {core_entry['sha256']})"
        )

    ui_entry: dict[str, Any] | None = None
    if ui_dir is not None:
        version = ui_version(ui_dir)
        ui_archive = zip_ui(ui_dir, version)
        (out_dir / "ui.zip").write_bytes(ui_archive)
        ui_entry = {
            "kind": "ui",
            "channel": channel,
            "id": "ui",
            "name": "Default UI",
            "version": version,
            "roles": [],
            "requires": [],
            "runtime": "wasm",
            "size": len(ui_archive),
            "sha256": hashlib.sha256(ui_archive).hexdigest(),
            "url": f"{base}/ui.zip",
        }
        print(
            f"packed ui v{version} ({ui_entry['size']} bytes, "
            f"sha256 {ui_entry['sha256']})"
        )

    if core_entry is not None or ui_entry is not None:
        packages: list[dict[str, Any]] = []
        if core_entry is not None:
            packages.append(core_entry)
        if ui_entry is not None:
            packages.append(ui_entry)
        for entry, runtime in plugins:
            packages.append(
                dict(entry, kind="plugin", channel=channel, runtime=runtime)
            )
        catalog_v2 = {"schema": 2, "channel": channel, "packages": packages}
        (out_dir / "catalog-v2.json").write_text(
            json.dumps(catalog_v2, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        print(
            f"wrote catalog-v2.json (schema 2, channel {channel}, "
            f"{len(packages)} package(s))"
        )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    pack = sub.add_parser(
        "package", help="zip plugin/core/UI bundles and write the catalogs"
    )
    pack.add_argument(
        "--input",
        "--plugins-dir",
        dest="input",
        required=True,
        type=Path,
        help="plugin-pack directory",
    )
    pack.add_argument("--out", required=True, type=Path, help="output directory")
    pack.add_argument(
        "--base-url",
        required=True,
        help="https base URL where the <id>.zip assets are published",
    )
    pack.add_argument(
        "--ui-dir",
        type=Path,
        default=None,
        help="source UI directory to pack into ui.zip and catalog-v2.json",
    )
    pack.add_argument(
        "--core-pack",
        type=Path,
        default=None,
        help="directory with core.toml + core.wasm to pack into core.zip and catalog-v2.json",
    )
    pack.add_argument(
        "--channel",
        default="stable",
        help="catalog channel recorded in catalog-v2.json top level and per package (default: stable)",
    )
    args = parser.parse_args()
    if args.command == "package":
        package(
            args.input,
            args.out,
            args.base_url,
            args.ui_dir,
            args.core_pack,
            args.channel,
        )


if __name__ == "__main__":
    main()
