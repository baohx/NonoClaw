#!/usr/bin/env python3
"""Fail-closed content checks for a Windows portable NonoClaw ZIP."""

import argparse
import json
import struct
import sys
import zipfile
from pathlib import PurePosixPath

REQUIRED = (
    "NonoClaw.exe",
    "resources/nonoclaw/bin/nonoclaw.exe",
    "resources/nonoclaw/frontend/dist/index.html",
    "templates/settings.json",
    "runtime/node/node.exe",
    "runtime/node/npm.cmd",
    "runtime/node/npx.cmd",
    "runtime/node/vcruntime140.dll",
    "runtime/python/python.exe",
    "runtime/python/vcruntime140.dll",
    "runtime/python/Lib/site-packages/markitdown/__main__.py",
    "runtime/bin/rg.exe",
    "runtime/bin/markitdown.cmd",
    "runtime/git/cmd/git.exe",
    "runtime/poppler/Library/bin/pdftotext.exe",
    "启动说明.txt",
    "命令行.bat",
)
FORBIDDEN_PARTS = {"plugins", "node-mcp", "python-mcp", "rust", ".git"}


def is_windows_x64(data, name):
    if len(data) < 64 or data[:2] != b"MZ":
        raise ValueError(f"{name}: not a Windows PE executable")
    pe_offset = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe_offset:pe_offset + 4] != b"PE\0\0":
        raise ValueError(f"{name}: invalid PE signature")
    machine = struct.unpack_from("<H", data, pe_offset + 4)[0]
    if machine != 0x8664:
        raise ValueError(f"{name}: expected x64 PE, machine=0x{machine:04x}")


def reject_host_paths(value, path="settings"):
    if isinstance(value, dict):
        for key, item in value.items():
            reject_host_paths(item, f"{path}.{key}")
    elif isinstance(value, list):
        for index, item in enumerate(value):
            reject_host_paths(item, f"{path}[{index}]")
    elif isinstance(value, str):
        forbidden = ("/home/", "/Users/", "${HOME}", "${USERPROFILE}", "127.0.0.1:20171")
        if value.startswith(("/", "~/")) or any(item in value for item in forbidden):
            raise ValueError(f"non-portable value at {path}")
        if len(value) >= 3 and value[1:3] in (":\\", ":/"):
            raise ValueError(f"absolute Windows path at {path}")


def verify(zip_path):
    errors = []
    with zipfile.ZipFile(zip_path) as archive:
        if archive.testzip() is not None:
            raise ValueError("corrupt ZIP member")
        names = archive.namelist()
        roots = {PurePosixPath(name).parts[0] for name in names if name}
        if len(roots) != 1 or next(iter(roots)) != "NonoClawPortable-electron":
            errors.append("ZIP must contain only the NonoClawPortable-electron directory")
        for relative in REQUIRED:
            name = f"NonoClawPortable-electron/{relative}"
            if name not in names:
                errors.append(f"missing: {relative}")
        for name in names:
            parts = PurePosixPath(name).parts
            if any(part in FORBIDDEN_PARTS for part in parts):
                errors.append(f"forbidden plugin/MCP/Rust content: {name}")
            if PurePosixPath(name).name.lower() in {"rustc.exe", "cargo.exe", "rustup.exe"}:
                errors.append(f"Rust toolchain is not portable scope: {name}")
        for info in archive.infolist():
            name = info.filename
            data = archive.read(name)
            if data.startswith(b"\x7fELF"):
                errors.append(f"Linux ELF content is forbidden: {name}")
            if name.lower().endswith(".exe"):
                try:
                    is_windows_x64(data, name)
                except ValueError as error:
                    errors.append(str(error))
            if name.endswith(("启动说明.txt", "命令行.bat")) and not info.flag_bits & 0x800:
                errors.append(f"Chinese ZIP filename lacks UTF-8 flag: {name}")
        settings_name = "NonoClawPortable-electron/templates/settings.json"
        if settings_name in names:
            settings = json.loads(archive.read(settings_name).decode("utf-8"))
            if settings.get("mcpServers") != {}:
                errors.append("settings must contain an empty mcpServers object")
            if settings.get("proxy"):
                errors.append("build-host proxy leaked into portable settings")
            if settings.get("proxyMode"):
                errors.append("build-host proxyMode leaked into portable settings")
            try:
                reject_host_paths(settings)
            except ValueError as error:
                errors.append(str(error))
            credentials = bool(settings.get("env")) or any(
                isinstance(model, dict) and model.get("apiKey")
                for group in ("models", "videoModels")
                for model in settings.get(group, [])
            )
            print(f"Authorized credential-bearing configuration: {'yes' if credentials else 'no'}")
        for relative in REQUIRED[:2]:
            name = f"NonoClawPortable-electron/{relative}"
            if name in names:
                try:
                    is_windows_x64(archive.read(name), relative)
                except ValueError as error:
                    errors.append(str(error))
        launcher = "NonoClawPortable-electron/命令行.bat"
        if launcher in names:
            content = archive.read(launcher)
            if not content.startswith(b"@echo off\r\n") or b"%~dp0" not in content:
                errors.append("launcher must use CRLF and package-relative paths")
    if errors:
        for error in errors:
            print(f"FAIL: {error}", file=sys.stderr)
        raise SystemExit(1)
    print("PASS: ZIP integrity, Windows x64 executables, relative paths, no MCP/plugins/Rust")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("zip")
    args = parser.parse_args()
    verify(args.zip)
