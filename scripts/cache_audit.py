#!/usr/bin/env python3
"""cache_audit.py — offline prompt-cache hit-rate audit over session JSONL.

B1 of artifacts/spec-shrink-speedup.md. Read-only. Run on the HOST (the
sandbox cannot see ~/.nonoclaw). Produces the attribution table that
decides whether B2 (fix) is warranted or everything left is structural.

Usage:
    python3 scripts/cache_audit.py [--root ~/.nonoclaw/projects] [--days 30]
                                  [--min-turns 3] [--low 0.6] [--limit 40]

Scans <root>/*/sessions/*.jsonl, groups lines into runs (a run = lines
between `run_start`-ish boundaries; we approximate by consecutive
`run_outcome` rows in file order — one run_outcome per run by contract).

Denominator per api_format (session.rs RunOutcome doc):
    anthropic: input + cache_read + cache_creation   (input EXCLUDES cache)
    openai / responses / gemini / "": input           (cached embedded)
Legacy rows with no api_format use the counter-shape heuristic from
dream.rs: if cache_read >= input it is Anthropic-shaped.

Attribution signals collected per run:
    turns, status, compactions (count of `compaction_boundary` lines
    before the outcome), tool_search calls, skill activations, total
    input / read / creation tokens.
"""
import argparse
import json
import os
import sys
import time
from collections import Counter


def iter_sessions(root, days):
    cutoff = time.time() - days * 86400
    for proj in sorted(os.listdir(root)):
        sdir = os.path.join(root, proj, "sessions")
        if not os.path.isdir(sdir):
            continue
        for fn in sorted(os.listdir(sdir)):
            if not fn.endswith(".jsonl"):
                continue
            path = os.path.join(sdir, fn)
            try:
                if os.path.getmtime(path) < cutoff:
                    continue
            except OSError:
                continue
            yield proj, fn, path


def parse_session(path):
    """Yield (run_dict, events) per run_outcome row. events are the
    JSONL lines observed since the previous run_outcome (or file start)."""
    events = []
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                row = json.loads(line)
            except json.JSONDecodeError:
                continue
            kind = row.get("kind")
            if kind == "run_outcome":
                yield row, events
                events = []
            else:
                events.append(row)


def is_anthropic_shaped(row):
    fmt = (row.get("api_format") or "").lower()
    if fmt == "anthropic":
        return True
    if fmt in ("openai", "responses", "gemini"):
        return False
    # legacy: no api_format — counter-shape heuristic (dream.rs)
    return row.get("cache_read_tokens", 0) >= max(row.get("input_tokens", 0), 1)


def hit_rate(row):
    """Per-run (hr, denominator). Denominator depends on dialect — mixing
    dialects under one aggregate denominator is the dream.rs regression."""
    inp = row.get("input_tokens", 0)
    rd = row.get("cache_read_tokens", 0)
    cr = row.get("cache_creation_tokens", 0)
    denom = inp + rd + cr if is_anthropic_shaped(row) else inp
    if denom == 0:
        return None, 0
    return rd / denom, denom


def attribution(events):
    compactions = 0
    tool_search = 0
    skill_acts = 0
    for ev in events:
        kind = ev.get("kind")
        if kind == "compaction_boundary":
            compactions += 1
        # traces arrive in batches: {"kind":"trace","events":[...]}
        if kind == "trace":
            for t in ev.get("events", []) or []:
                name = str(t.get("type", "") or t.get("kind", ""))
                if "compact" in name.lower():
                    compactions += 1
        # tool_use blocks inside message rows
        if kind == "message":
            content = ev.get("content")
            if isinstance(content, list):
                for blk in content:
                    if not isinstance(blk, dict) or blk.get("type") != "tool_use":
                        continue
                    name = blk.get("name", "")
                    if name in ("ToolSearch", "tool_search", "MCPSelect"):
                        tool_search += 1
                    if name == "Skill":
                        skill_acts += 1
    return compactions, tool_search, skill_acts


def pct(xs, p):
    if not xs:
        return 0.0
    xs = sorted(xs)
    k = max(0, min(len(xs) - 1, round(p / 100 * (len(xs) - 1))))
    return xs[k]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default=os.path.expanduser("~/.nonoclaw/projects"))
    ap.add_argument("--days", type=int, default=30)
    ap.add_argument("--min-turns", type=int, default=3,
                    help="runs with fewer turns are excluded from the "
                         "steady-state view (warm-up noise)")
    ap.add_argument("--low", type=float, default=0.6,
                    help="hit-rate threshold for the low-hit table")
    ap.add_argument("--limit", type=int, default=40, help="max low-hit rows")
    args = ap.parse_args()

    runs = []
    legacy = 0
    zero = 0
    for proj, fn, path in iter_sessions(args.root, args.days):
        for row, events in parse_session(path):
            hr, den = hit_rate(row)
            if hr is None:
                zero += 1
                continue
            if not row.get("api_format"):
                legacy += 1
            comp, ts, sk = attribution(events)
            runs.append({
                "proj": proj, "session": fn, "run": row.get("run_id", "")[:8],
                "status": row.get("status"), "turns": row.get("turns", 0),
                "fmt": row.get("api_format") or "legacy",
                "in": row.get("input_tokens", 0),
                "read": row.get("cache_read_tokens", 0),
                "create": row.get("cache_creation_tokens", 0),
                "den": den,
                "hr": hr, "comp": comp, "tsearch": ts, "skill": sk,
            })

    print(f"runs: {len(runs)}  legacy(no api_format): {legacy}  "
          f"zero-input skipped: {zero}  window: {args.days}d")
    if not runs:
        print("no data — check --root / --days")
        return 0

    steady = [r for r in runs if r["turns"] >= args.min_turns]
    print(f"steady-state (turns>={args.min_turns}): {len(steady)} runs")

    for label, pop in (("ALL", runs), ("STEADY", steady)):
        if not pop:
            continue
        hrs = [r["hr"] for r in pop]
        tot_in = sum(r["in"] for r in pop)
        tot_read = sum(r["read"] for r in pop)
        tot_cr = sum(r["create"] for r in pop)
        tot_den = sum(r["den"] for r in pop)
        agg = tot_read / tot_den if tot_den else 0
        print(f"\n[{label}] hit_rate p10={pct(hrs,10):.2f} p50={pct(hrs,50):.2f} "
              f"p90={pct(hrs,90):.2f}  token-weighted={agg:.2%}")
        print(f"      tokens: input={tot_in:,} read={tot_read:,} create={tot_cr:,}")
        by_fmt = Counter(r["fmt"] for r in pop)
        print(f"      by api_format: {dict(by_fmt)}")

    low = sorted((r for r in steady if r["hr"] < args.low),
                 key=lambda r: r["hr"])[: args.limit]
    print(f"\nLOW-HIT runs (steady, hr<{args.low}): "
          f"{sum(1 for r in steady if r['hr'] < args.low)} total, "
          f"showing {len(low)}")
    if low:
        print(f"{'hr':>5} {'turns':>5} {'in':>9} {'read':>9} {'create':>8} "
              f"{'cmp':>3} {'ts':>3} {'sk':>3} {'fmt':<9} status  run")
        for r in low:
            print(f"{r['hr']:5.2f} {r['turns']:5d} {r['in']:9,d} {r['read']:9,d} "
                  f"{r['create']:8,d} {r['comp']:3d} {r['tsearch']:3d} "
                  f"{r['skill']:3d} {r['fmt']:<9} {r['status'] or '':<7} {r['run']}")

    # correlation hints
    def mean(xs):
        xs = list(xs)
        return sum(xs) / len(xs) if xs else 0.0
    for key in ("comp", "tsearch", "skill"):
        hit = [r["hr"] for r in steady if r[key] > 0]
        miss = [r["hr"] for r in steady if r[key] == 0]
        if hit:
            print(f"\n{key}>0 runs: n={len(hit)} mean hr={mean(hit):.2f}   |   "
                  f"{key}=0 runs: n={len(miss)} mean hr={mean(miss):.2f}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
