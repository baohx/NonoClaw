#!/usr/bin/env python3
"""Project Linux user settings into a relocatable, MCP-free Windows template."""

import argparse
import json
import sys
from pathlib import Path, PureWindowsPath


sys.path.insert(0, str(Path(__file__).resolve().parent))
from portable_credentials import sanitize


def portable_settings(source):
    """Return a sanitized copy without expanding API keys."""
    result = sanitize(source, source.get("env") or {})
    # Do not carry the historical 150K fallback into a new portable install.
    # The engine derives the threshold from each selected model's context
    # window.  Users who intentionally choose a lower limit can still add
    # compactThreshold after installation.
    result.pop("compactThreshold", None)
    # Build-host network settings, not a recipient's Windows network.
    result.pop("proxy", None)
    result.pop("proxyMode", None)
    result["mcpServers"] = {}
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
    args = parser.parse_args()
    source = json.loads(args.source.read_text(encoding="utf-8"))
    result = portable_settings(source)
    validate_relative_paths(result)
    args.destination.parent.mkdir(parents=True, exist_ok=True)
    args.destination.write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    main()
