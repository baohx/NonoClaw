#!/usr/bin/env python3
"""Regression test for cache_audit.py — guards the per-run denominator
(the >100% aggregate regression, same family as dream.rs's hit-rate bug).
Run: python3 scripts/test_cache_audit.py"""
import json
import os
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))


def write(path, rows):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        for r in rows:
            f.write(json.dumps(r) + "\n")


def main():
    now = int(time.time())
    tool = lambda n: {"kind": "message", "role": "assistant",
                      "content": [{"type": "tool_use", "name": n, "id": "x"}]}
    outcome = lambda rid, turns, inp, rd, cr, fmt: {
        "kind": "run_outcome", "run_id": rid, "status": "done", "reward": 1,
        "turns": turns, "detail": "ok", "ts": now, "input_tokens": inp,
        "cache_read_tokens": rd, "cache_creation_tokens": cr, "api_format": fmt}

    with tempfile.TemporaryDirectory() as root:
        a = os.path.join(root, "projA", "sessions", "s.jsonl")
        b = os.path.join(root, "projB", "sessions", "s.jsonl")
        write(a, [tool("Read"), {"kind": "compaction_boundary"}, tool("Read"),
                  outcome("r-anth-high", 10, 5000, 90000, 5000, "anthropic")])
        write(a.replace("s.jsonl", "t.jsonl"),
              [tool("Read"), outcome("r-anth-low", 6, 40000, 10000, 5000, "anthropic")])
        write(b, [tool("Read"), outcome("r-openai", 5, 100000, 80000, 0, "openai")])
        write(b.replace("s.jsonl", "t.jsonl"),
              [tool("Read"), outcome("r-legacy", 4, 5000, 95000, 5000, "")])
        # excluded: short run, zero-input run
        write(b.replace("s.jsonl", "u.jsonl"),
              [outcome("r-short", 2, 1000, 0, 0, "anthropic")])
        write(b.replace("s.jsonl", "v.jsonl"),
              [outcome("r-zero", 0, 0, 0, 0, "anthropic")])

        out = subprocess.run(
            [sys.executable, os.path.join(HERE, "cache_audit.py"),
             "--root", root, "--days", "1", "--min-turns", "3", "--low", "0.6"],
            capture_output=True, text=True, check=True).stdout

    # steady: 4 runs; token-weighted = 275000 / 360000 = 76.39%
    assert "steady-state (turns>=3): 4 runs" in out, out
    assert "runs: 5 " in out and "zero-input skipped: 1" in out, out
    assert "[STEADY]" in out
    steady_line = [l for l in out.splitlines() if l.startswith("[STEADY]")][0]
    assert "token-weighted=76.39%" in steady_line, steady_line
    # per-run: anthropic denominator excludes nothing; openai embedded
    assert "p10=0.18" in steady_line and "p90=0.90" in steady_line, steady_line
    # low-hit table names the compaction-heavy run — but r-anth-low has no
    # compaction in this fixture; the 0.18 one is r-anth-low itself
    assert "0.18" in out and "r-anth-l" in out, out
    print("cache_audit regression: OK")


if __name__ == "__main__":
    main()
