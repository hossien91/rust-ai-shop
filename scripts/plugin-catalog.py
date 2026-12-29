#!/usr/bin/env python3
"""Package built WASM plugin bundles and emit the runtime plugin catalog.

CI builds every plugin for wasm32-wasip1 into `plugin-pack/<id>/`
(`plugin.toml` + `plugin.wasm`). This script turns each directory into a
`<id>.zip` — manifest and module at the archive root, the shape the host's
installer expects — then writes `catalog.json`, the file the Android shell
fetches to offer runtime installs. Every entry pins the archive SHA-256 so
the host can verify the bytes before unpacking, and carries the bundle's
https URL so the shell installs with `POST /plugins/install`.

Usage:
    plugin-catalog.py package --input plugin-pack --out plugin-dist \
        --base-url https://github.com/OWNER/REPO/releases/download/plugins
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


def zip_bundle(plugin_dir: Path) -> bytes:
    manifest_text = (plugin_dir / "plugin.toml").read_bytes()
    wasm_path = plugin_dir / "plugin.wasm"
    try:
        wasm = wasm_path.read_bytes()
    except OSError as error:
        fail(f"cannot read {wasm_path}: {error}")
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, data in (("plugin.toml", manifest_text), ("plugin.wasm", wasm)):
            info = zipfile.ZipInfo(name, date_time=ZIP_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            archive.writestr(info, data)
    return buffer.getvalue()


def package(input_dir: Path, out_dir: Path, base_url: str) -> None:
    if not input_dir.is_dir():
        fail(f"input directory not found: {input_dir}")
    plugin_dirs = sorted(path for path in input_dir.iterdir() if path.is_dir())
    if not plugin_dirs:
        fail(f"no plugin directories under {input_dir}")
    base = base_url.rstrip("/")
    if not base.startswith("https://"):
        fail(f"base url must use https:// (got `{base_url}`)")

    out_dir.mkdir(parents=True, exist_ok=True)
    entries: list[dict[str, Any]] = []
    seen: set[str] = set()
    for plugin_dir in plugin_dirs:
        manifest = read_manifest(plugin_dir)
        plugin_id = manifest["id"]
        if plugin_id in seen:
            fail(f"duplicate plugin id `{plugin_id}`")
        seen.add(plugin_id)
        archive = zip_bundle(plugin_dir)
        (out_dir / f"{plugin_id}.zip").write_bytes(archive)
        entries.append(
            {
                "id": plugin_id,
                "name": manifest["name"],
                "version": manifest["version"],
                "roles": sorted(manifest.get("provides", {}).keys()),
                "requires": sorted(manifest.get("requires", {}).keys()),
                "size": len(archive),
                "sha256": hashlib.sha256(archive).hexdigest(),
                "url": f"{base}/{plugin_id}.zip",
            }
        )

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


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    pack = sub.add_parser("package", help="zip plugin bundles and write catalog.json")
    pack.add_argument("--input", required=True, type=Path, help="plugin-pack directory")
    pack.add_argument("--out", required=True, type=Path, help="output directory")
    pack.add_argument(
        "--base-url",
        required=True,
        help="https base URL where the <id>.zip assets are published",
    )
    args = parser.parse_args()
    if args.command == "package":
        package(args.input, args.out, args.base_url)


if __name__ == "__main__":
    main()
