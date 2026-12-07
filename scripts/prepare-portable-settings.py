#!/usr/bin/env python3
"""Project Linux user settings into a relocatable, MCP-free Windows template."""

import argparse
import copy
import json
import os
from pathlib import Path, PureWindowsPath


def _resolve_references(value, env):
    if isinstance(value, dict):
        result = {}
        for key, item in value.items():
            if key in {"apiKey", "api_key", "apikey"} and isinstance(item, str):
                result[key] = env.get(item[1:], item) if item.startswith("$") else item
            else:
                result[key] = _resolve_references(item, env)
        return result
    if isinstance(value, list):
        return [_resolve_references(item, env) for item in value]
    return value


def portable_settings(source, include_secrets=False):
    """Return a copy; never mutate the caller's Linux settings."""
    result = _resolve_references(copy.deepcopy(source), source.get("env") or {})
    # Build-host network settings, not a recipient's Windows network.
    result.pop("proxy", None)
    result.pop("proxyMode", None)
    result["mcpServers"] = {}
    if not include_secrets:
        result["env"] = {}
        for section in ("models", "videoModels"):
            for model in result.get(section, []):
                if isinstance(model, dict) and "apiKey" in model:
                    model["apiKey"] = ""
        if isinstance(result.get("docModel"), dict):
            result["docModel"]["apiKey"] = ""
        result["jev"] = {}
        result["providerBilling"] = {}
    root = "${NONOCLAW_HOME}\\.."
    result["executables"] = {
        "node": {"node": {"path": root + r"\runtime\node\node.exe"}},
        "python": {"python": {"path": root + r"\runtime\python\python.exe"}},
    }
    return result


def validate_relative_paths(value, location="settings"):
    if isinstance(value, dict):
        for key, item in value.items():
            validate_relative_paths(item, f"{location}.{key}")
    elif isinstance(value, list):
        for index, item in enumerate(value):
            validate_relative_paths(item, f"{location}[{index}]")
    elif isinstance(value, str):
        if value.startswith(("/", "~/")) or "/home/" in value or "/Users/" in value:
            raise ValueError(f"host-specific path at {location}")
        if value.startswith("${HOME}") or value.startswith("${USERPROFILE}"):
            raise ValueError(f"non-portable placeholder at {location}")
        if PureWindowsPath(value).is_absolute():
            raise ValueError(f"absolute Windows path at {location}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--include-current-secrets", action="store_true")
    args = parser.parse_args()
    source = json.loads(args.source.read_text(encoding="utf-8"))
    result = portable_settings(source, args.include_current_secrets)
    validate_relative_paths(result)
    args.destination.parent.mkdir(parents=True, exist_ok=True)
    args.destination.write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    main()
