#!/usr/bin/env python3
"""
Fast (<1s) payload stamper for MyDaw Offline Installer.

Usage:
  # Stamp a Windows stub .exe with an offline payload ZIP:
  python tools/stamp_payload.py --stub target/release/mydaw-offline-installer.exe \
      --payload MyDaw_Offline_win64.zip \
      --out MyDaw_Offline_Setup_win64.exe \
      --version 3.0.0 --platform win64

  # Stamp a macOS .app bundle (places payload.zip in Contents/Resources and re-signs on macOS):
  python tools/stamp_payload.py --stub "MyDaw Offline Installer.app" \
      --payload MyDaw_Offline_macos_arm64.zip \
      --out "MyDaw_Offline_Setup_macos_arm64.app" \
      --version 3.0.0 --platform macos_arm64
"""

import argparse
import io
import json
import os
import platform
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

TRAILER_MAGIC = b"MYDAWZIP"
TRAILER_FOOTER_LEN = 24


def strip_existing_trailer(stub_bytes: bytes) -> bytes:
    if len(stub_bytes) >= TRAILER_FOOTER_LEN and stub_bytes[-8:] == TRAILER_MAGIC:
        offset, length = struct.unpack("<QQ", stub_bytes[-24:-8])
        if offset + length == len(stub_bytes) - TRAILER_FOOTER_LEN:
            return stub_bytes[:offset]
    return stub_bytes


def infer_meta_and_prepare_zip(payload_path: Path, version: str | None, plat: str | None) -> bytes:
    raw = payload_path.read_bytes()
    with zipfile.ZipFile(io.BytesIO(raw), "r") as zin:
        names = [n.replace("\\", "/") for n in zin.namelist()]
        has_meta = any(n.lower() == "offline_meta.json" for n in names)

        plugin_file = ""
        config_zip = ""
        for n in names:
            low = n.lower()
            if low.startswith("userplugins/reaper_mydaw_"):
                plugin_file = n.rsplit("/", 1)[-1]
            elif low.startswith("data/mydaw/mydaw_config_") and low.endswith(".zip"):
                config_zip = n.rsplit("/", 1)[-1]

        if not plugin_file or not config_zip:
            raise ValueError(
                f"Payload ZIP must contain UserPlugins/reaper_MyDaw_* and Data/MyDaw/mydaw_config_*.zip (found: {names})"
            )

        if has_meta and not version and not plat:
            return raw

        existing_meta = {}
        if has_meta:
            for n in zin.namelist():
                if n.replace("\\", "/").lower() == "offline_meta.json":
                    existing_meta = json.loads(zin.read(n).decode("utf-8"))
                    break

        inferred_plat = plat or existing_meta.get("platform")
        if not inferred_plat:
            comb = f"{plugin_file} {config_zip}".lower()
            if "win64" in comb or plugin_file.lower().endswith(".dll"):
                inferred_plat = "win64"
            elif "arm64" in comb:
                inferred_plat = "macos_arm64"
            elif "x64" in comb:
                inferred_plat = "macos_x64"
            else:
                inferred_plat = "unknown"

        meta = {
            "version": version or existing_meta.get("version") or "3.0.0",
            "platform": inferred_plat,
            "plugin_file": plugin_file,
            "config_zip": config_zip,
        }

        out_buf = io.BytesIO()
        with zipfile.ZipFile(out_buf, "w") as zout:
            for item in zin.infolist():
                norm = item.filename.replace("\\", "/")
                if norm.lower() == "offline_meta.json":
                    continue
                comp = zipfile.ZIP_STORED if norm.lower().endswith(".zip") else item.compress_type
                zout.writestr(item.filename, zin.read(item.filename), compress_type=comp)
            zout.writestr(
                "offline_meta.json",
                json.dumps(meta, indent=2).encode("utf-8"),
                compress_type=zipfile.ZIP_DEFLATED,
            )

        return out_buf.getvalue()


def stamp_binary(stub_path: Path, payload_bytes: bytes, out_path: Path) -> None:
    stub_bytes = strip_existing_trailer(stub_path.read_bytes())
    offset = len(stub_bytes)
    length = len(payload_bytes)
    footer = struct.pack("<QQ8s", offset, length, TRAILER_MAGIC)

    out_path.parent.mkdir(parents=True, exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(stub_bytes)
        f.write(payload_bytes)
        f.write(footer)

    if platform.system() != "Windows":
        os.chmod(out_path, 0o755)


def stamp_macos_app(stub_app: Path, payload_bytes: bytes, out_app: Path) -> None:
    if out_app.exists():
        shutil.rmtree(out_app)
    out_app.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(stub_app, out_app, symlinks=True)

    res_dir = out_app / "Contents" / "Resources"
    res_dir.mkdir(parents=True, exist_ok=True)
    (res_dir / "payload.zip").write_bytes(payload_bytes)

    if platform.system() == "Darwin":
        subprocess.run(
            ["codesign", "--force", "--deep", "--sign", "-", str(out_app)],
            check=True,
        )
    else:
        print(
            "Warning: stamping macOS .app outside macOS skips ad-hoc codesign; "
            "run stamp_payload.py on a macOS runner for release builds.",
            file=sys.stderr,
        )


def stamp_macos_app_zip(stub_zip: Path, payload_bytes: bytes, out_path: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="mydaw_stamp_") as tmp:
        tmp_dir = Path(tmp)
        unpack_dir = tmp_dir / "unpack"
        unpack_dir.mkdir(parents=True, exist_ok=True)

        if platform.system() == "Darwin":
            subprocess.run(
                ["ditto", "-x", "-k", str(stub_zip), str(unpack_dir)],
                check=True,
            )
        else:
            with zipfile.ZipFile(stub_zip, "r") as zin:
                zin.extractall(unpack_dir)

        apps = [p for p in unpack_dir.iterdir() if p.is_dir() and p.suffix == ".app"]
        if not apps:
            raise ValueError(f"No .app bundle found inside {stub_zip}")
        src_app = apps[0]

        want_zip = out_path.name.lower().endswith(".zip")
        if want_zip:
            out_app_name = out_path.name[:-4]
            if not out_app_name.lower().endswith(".app"):
                out_app_name = src_app.name
            staged_app = tmp_dir / out_app_name
            stamp_macos_app(src_app, payload_bytes, staged_app)

            out_path.parent.mkdir(parents=True, exist_ok=True)
            if out_path.exists():
                out_path.unlink()

            if platform.system() == "Darwin":
                subprocess.run(
                    [
                        "ditto",
                        "-c",
                        "-k",
                        "--sequesterRsrc",
                        "--keepParent",
                        str(staged_app),
                        str(out_path),
                    ],
                    check=True,
                )
            else:
                with zipfile.ZipFile(out_path, "w", compression=zipfile.ZIP_DEFLATED) as zout:
                    for file_path in sorted(staged_app.rglob("*")):
                        if file_path.is_dir():
                            continue
                        rel = file_path.relative_to(tmp_dir).as_posix()
                        comp = zipfile.ZIP_STORED if rel.lower().endswith(".zip") else zipfile.ZIP_DEFLATED
                        info = zipfile.ZipInfo(rel)
                        if "/Contents/MacOS/" in f"/{rel}":
                            info.external_attr = 0o100755 << 16
                        else:
                            info.external_attr = 0o100644 << 16
                        zout.writestr(info, file_path.read_bytes(), compress_type=comp)
        else:
            stamp_macos_app(src_app, payload_bytes, out_path)


def main() -> int:
    parser = argparse.ArgumentParser(description="Stamp MyDaw offline payload into installer stub")
    parser.add_argument("--stub", required=True, help="Path to stub binary (.exe), macOS .app bundle, or .app.zip")
    parser.add_argument("--payload", required=True, help="Path to MyDaw_Offline_*.zip payload archive")
    parser.add_argument("--out", required=True, help="Output stamped installer path (.exe, .app, or .app.zip)")
    parser.add_argument("--version", default=None, help="Override/inject version in offline_meta.json (e.g. 3.0.0)")
    parser.add_argument("--platform", default=None, help="Override/inject platform (win64 | macos_arm64 | macos_x64)")
    args = parser.parse_args()

    stub_path = Path(args.stub)
    payload_path = Path(args.payload)
    out_path = Path(args.out)

    if not stub_path.exists():
        print(f"Error: stub not found: {stub_path}", file=sys.stderr)
        return 1
    if not payload_path.is_file():
        print(f"Error: payload ZIP not found: {payload_path}", file=sys.stderr)
        return 1

    payload_bytes = infer_meta_and_prepare_zip(payload_path, args.version, args.platform)

    if stub_path.is_dir() and stub_path.suffix == ".app":
        stamp_macos_app(stub_path, payload_bytes, out_path)
    elif stub_path.is_file() and stub_path.name.lower().endswith(".app.zip"):
        stamp_macos_app_zip(stub_path, payload_bytes, out_path)
    else:
        stamp_binary(stub_path, payload_bytes, out_path)

    print(f"Stamped {out_path} ({len(payload_bytes):,} bytes payload)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
