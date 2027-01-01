#!/usr/bin/env python3
"""Judge a perf check's runs against its budgets (`scripts/perf/check.sh`).

Usage: summarize.py <budgets.json> <results.jsonl> <machine.json> [--self-test]

Each line of results.jsonl is one run of one scenario: a `hub-idle.sh` or
`idle-cpu.sh` JSON line, or a bench report wrapped as
`{"suite": "active", "scenario": "bench", "report": {...}}`. Runs of a
scenario are grouped and each budgeted metric is judged on them:

- PASS        within budget.
- FAIL        a measured regression: over budget on a run that is complete
              and, for a noise-sensitive metric (CPU, latency, memory), over
              on every run while the machine wasn't overloaded.
- NOISY       over budget, but on a machine too loaded to tell, or not on
              every run.
- INCOMPLETE  not measured: the scenario didn't run, the window was occluded
              (a locked screen draws nothing), the spawn interposer didn't
              load, or the value says the measurement didn't happen.

Prints a table and a verdict, writes summary.md and summary.json next to
results.jsonl, and exits 0 (all PASS), 1 (a FAIL: regression) or 3 (no
FAIL, but NOISY or INCOMPLETE: rerun before trusting it).

With --self-test the expectation flips: the runs are of a build with the
regressions brought back, and every budget marked `selftest` must FAIL
(exit 0 if each does, 1 if one passed, 3 if one couldn't be measured).
"""

import json
import os
import statistics
import sys


def flatten_bench(report):
    """A bench report as flat records, one per bench case."""
    out = []
    # A stream case that painted nothing ran in a window nobody could see
    # (covered, or on a locked screen): its frames and latencies, and the
    # other cases' that need the window, aren't measurements.
    cases = report.get("cases") or []
    occluded = bool(cases) and all(c["frames"] == 0 for c in cases)
    base = {"suite": "active", "load_avg_1m": report.get("load_average"),
            "screen_locked": report.get("screen_locked", False) or occluded}
    for c in cases:
        out.append(dict(base, scenario=f"stream-{c['input']}-{c['source']}",
                        palette_p50_ms=c["palette_ms"]["p50"] if c["palette_ms"]["n"] else None,
                        palette_max_ms=c["palette_ms"]["max"] if c["palette_ms"]["n"] else None,
                        frame_p95_ms=c["frame_ms"]["p95"] if c["frame_ms"]["n"] else None,
                        fps=c["fps"], app_cpu_pct=c["cpu_pct"], timed_out=c["timed_out"]))
    m = report.get("many")
    if m:
        painted = m["switch_ms"]["n"]
        out.append(dict(base, scenario="many",
                        hidden_frames_per_s=m["hidden_frames"] / max(m["hidden_wall_s"], 0.001),
                        hidden_cpu_pct=m["hidden_cpu_pct"],
                        switch_p50_ms=m["switch_ms"]["p50"] if painted else None,
                        switch_max_ms=m["switch_ms"]["max"] if painted else None,
                        switch_failures=len(m["switch_failures"]),
                        shown_cpu_pct=m["shown_cpu_pct"]))
    c = report.get("churn")
    if c:
        def growth(a, b):
            return None if a is None or b is None else (b - a) / 1024.0
        # Waits for output fed, not painted: it measures the same occluded.
        out.append(dict(base, scenario="churn", occlusion_ok=True,
                        churn_failures=c["failures"],
                        attach_p50_ms=c["attach_ms"]["p50"] if c["attach_ms"]["n"] else None,
                        app_rss_growth_mib=growth(c["app_rss_before_kib"], c["app_rss_after_kib"]),
                        app_rss_after_mib=(c["app_rss_after_kib"] or 0) / 1024.0 or None,
                        sessions_rss_growth_mib=growth(c["sessions_rss_before_kib"], c["sessions_rss_after_kib"])))
    return out


def load_runs(path):
    runs = []
    with open(path) as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                r = json.loads(line)
            except ValueError:
                continue
            if r.get("suite") == "active" and "report" in r:
                for flat in flatten_bench(r["report"]):
                    if not flat.get("occlusion_ok"):
                        flat["screen_locked"] = flat["screen_locked"] or r.get("screen_locked", False)
                    flat["label"] = r.get("label", "")
                    runs.append(flat)
            else:
                runs.append(r)
    return runs


def judge(budget, runs, machine):
    """(verdict, value shown, why) for one budget over its scenario's runs."""
    metric, limit, kind = budget["metric"], budget["max"], budget["kind"]
    if not runs:
        return "INCOMPLETE", None, "the scenario didn't run"
    failed = [r for r in runs if r.get("error")]
    if failed:
        why = failed[0]["error"].rstrip(":").split(";")[0]
        if any(r.get("screen_locked") for r in failed):
            why += " (the screen was locked)"
        return "INCOMPLETE", None, f"{len(failed)} of {len(runs)} runs failed: {why}"
    if budget.get("needs_screen") and any(r.get("screen_locked") for r in runs):
        return "INCOMPLETE", None, "the window was occluded (a locked screen or a covering window): it drew nothing"
    hidden = [r for r in runs if "visible_pct" in r and r["visible_pct"] < 50]
    if budget.get("needs_screen") and hidden:
        return "INCOMPLETE", None, (f"no window was even half on screen on {len(hidden)} of {len(runs)} runs "
                                    "(covered, on another Space, or the screen locked)")
    if metric.endswith("spawns_per_min") and not all(r.get("spawns_counted", True) for r in runs):
        return "INCOMPLETE", None, "the spawn interposer didn't load"
    values = [r.get(metric) for r in runs]
    if any(v is None for v in values):
        return "INCOMPLETE", None, f"{metric} wasn't measured on {values.count(None)} of {len(values)} runs"
    floor = budget.get("min_valid")
    if floor is not None and min(values) < floor:
        return "INCOMPLETE", min(values), budget.get("min_valid_why", f"below {floor}: not a real measurement")
    med = statistics.median(values)
    shown = {"median": med, "min": min(values), "max": max(values), "runs": len(values)}
    if med <= limit and (kind == "count" or max(values) <= limit or len(values) > 2):
        return "PASS", shown, ""
    if kind == "count":
        return "FAIL", shown, budget.get("regression", "")
    ncpu = machine.get("ncpu") or 1
    ceiling = machine.get("load_ceiling_per_core", 0.75) * ncpu
    loads = [r.get("load_avg_1m") or 0 for r in runs]
    if med <= limit:
        return "NOISY", shown, "within budget at the median, over on one run"
    if statistics.median(loads) > ceiling:
        return "NOISY", shown, f"over budget, but the load average ({statistics.median(loads):.1f}) is above {ceiling:.0f}"
    if min(values) <= limit:
        return "NOISY", shown, "over budget at the median but not on every run"
    if len(values) == 1 and med <= 2 * limit:
        return "NOISY", shown, "over budget on the one run (less than twice it): rerun with more runs"
    return "FAIL", shown, budget.get("regression", "")


def fmt(v):
    if v is None:
        return "-"
    if isinstance(v, dict):
        if v["runs"] == 1:
            return f"{v['median']:.2f}"
        return f"{v['median']:.2f} ({v['min']:.2f}-{v['max']:.2f}, n={v['runs']})"
    return f"{v:.2f}"


def main(argv):
    if len(argv) < 4:
        print(__doc__)
        return 2
    budgets = json.load(open(argv[1]))
    runs = load_runs(argv[2])
    machine = json.load(open(argv[3]))
    machine.setdefault("load_ceiling_per_core", budgets.get("load_ceiling_per_core", 0.75))
    self_test = "--self-test" in argv
    rows = []
    for b in budgets["budgets"]:
        if self_test and not b.get("selftest"):
            continue
        ours = [r for r in runs if r.get("suite") == b["suite"]]
        # A self-test runs a scenario once per regression it brings back,
        # as `<scenario>@<regression>`: each is judged on its own.
        variants = sorted({r["scenario"] for r in ours if r.get("scenario", "").startswith(b["scenario"] + "@")})
        if not self_test or not variants:
            variants = [b["scenario"]]
        if not any(r.get("scenario") in variants for r in ours) and b["suite"] in machine.get("skipped_suites", []):
            continue
        for scenario in variants:
            mine = [r for r in ours if r.get("scenario") == scenario]
            verdict, value, why = judge(b, mine, machine)
            rows.append({"suite": b["suite"], "scenario": scenario, "metric": b["metric"],
                         "max": b["max"], "unit": b.get("unit", ""), "kind": b["kind"],
                         "verdict": verdict, "value": value, "why": why,
                         "provisional": b.get("provisional", False)})
    verdicts = [r["verdict"] for r in rows]
    if self_test:
        if "PASS" in verdicts or "NOISY" in verdicts:
            overall, code = "SELF-TEST FAILED: a reproduced regression wasn't caught", 1
        elif "INCOMPLETE" in verdicts or not rows:
            overall, code = "SELF-TEST INCONCLUSIVE: a reproduction couldn't be measured", 3
        else:
            overall, code = "SELF-TEST PASSED: every reproduced regression failed its budget", 0
    elif "FAIL" in verdicts:
        overall, code = "REGRESSION", 1
    elif "INCOMPLETE" in verdicts or "NOISY" in verdicts:
        overall, code = "INCONCLUSIVE (noisy or incomplete: not a pass)", 3
    else:
        overall, code = "PASS", 0

    lines = []
    m = machine
    lines.append(f"# Shelbi perf check: {overall}")
    lines.append("")
    lines.append(f"- Machine: {m.get('model', '?')}, {m.get('chip', '?')}, {m.get('ncpu', '?')} cores, "
                 f"{m.get('mem_gib', '?')} GiB, macOS {m.get('macos', '?')} ({m.get('hostname', '?')})")
    lines.append(f"- Build: {m.get('git_sha', '?')}{' (dirty)' if m.get('git_dirty') else ''}, "
                 f"hub `{m.get('shelbi_version', '?')}` ({m.get('hub_binary', '?')})")
    lines.append(f"- Load average: {m.get('load_start', '?')} at start, {m.get('load_end', '?')} at end; "
                 f"power: {m.get('power', '?')}; screen locked: {m.get('screen_locked', '?')}")
    lines.append(f"- Runs per scenario: {m.get('runs', '?')}; when: {m.get('when', '?')}")
    lines.append("")
    lines.append("| Verdict | Suite | Scenario | Metric | Value (median, range) | Budget | Note |")
    lines.append("|---|---|---|---|---|---|---|")
    for r in rows:
        note = r["why"] + (" (provisional budget)" if r["provisional"] else "")
        lines.append(f"| {r['verdict']} | {r['suite']} | {r['scenario']} | {r['metric']} | "
                     f"{fmt(r['value'])} | <= {r['max']} {r['unit']} | {note.strip()} |")
    lines.append("")
    lines.append(f"**{overall}**")
    text = "\n".join(lines)
    print(text)
    out_dir = os.path.dirname(os.path.abspath(argv[2]))
    with open(os.path.join(out_dir, "summary.md"), "w") as f:
        f.write(text + "\n")
    with open(os.path.join(out_dir, "summary.json"), "w") as f:
        json.dump({"overall": overall, "exit": code, "self_test": self_test,
                   "machine": machine, "rows": rows}, f, indent=2)
    return code


if __name__ == "__main__":
    sys.exit(main(sys.argv))
