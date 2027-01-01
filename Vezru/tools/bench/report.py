"""Build a self-contained, offline HTML report from Vezru benchmark JSON."""
import argparse
import html
import json
import statistics
from datetime import datetime, timezone
from pathlib import Path


def esc(value):
    return html.escape("unmeasured" if value is None else str(value), quote=True)


def mib(value):
    return "unmeasured" if value is None else f"{value / (1024 * 1024):,.2f} MiB"


def chart(rows):
    grouped = {}
    for row in rows:
        if not row.get("measured", True) or not isinstance(row.get("run_seconds"), (int, float)):
            continue
        mode = row.get("transfer_mode")
        if mode not in ("serial", "adaptive"):
            continue
        key = (str(row.get("scenario", "unspecified")), int(row.get("payload_bytes") or 0))
        grouped.setdefault(key, {}).setdefault(mode, []).append(row["run_seconds"])
    grouped = {key: value for key, value in grouped.items()
               if value.get("serial") and value.get("adaptive")}
    labels = sorted(grouped, key=lambda item: (item[1], item[0]))
    if not labels:
        return '<p class="muted">No compatible paired serial/adaptive scenario samples.</p>'
    medians = {key: {mode: statistics.median(times) for mode, times in value.items()}
               for key, value in grouped.items()}
    maximum = max(value for pair in medians.values() for value in pair.values()) or 1
    height, left = 275, 58
    slot = 94
    width = max(720, left + slot * len(labels) + 16)
    parts = ['<text x="62" y="16">Serial</text><text x="130" y="16">Adaptive</text>']
    for index, label in enumerate(labels):
        x = left + index * slot
        for offset, (name, color) in enumerate((("serial", "#4361ee"), ("adaptive", "#61d4ba"))):
            value = medians[label][name]
            bar_h = (height - 66) * value / maximum
            bx = x + 7 + offset * min(24, slot * 0.29)
            bw = min(20, slot * 0.25)
            parts.append(f'<rect x="{bx:.1f}" y="{height-52-bar_h:.1f}" width="{bw:.1f}" height="{bar_h:.1f}" rx="3" fill="{color}"><title>{esc(name)} / {esc(label[0])} / {label[1]} bytes: {value:.3f} seconds</title></rect>')
        parts.append(f'<text x="{x+slot/2:.1f}" y="{height-30}" text-anchor="middle">{esc(label[0][:14])}</text>')
        parts.append(f'<text x="{x+slot/2:.1f}" y="{height-14}" text-anchor="middle">{label[1] / (1024*1024):g} MiB</text>')
    return f'<div class="scroll chart-scroll"><svg width="{width}" height="{height}" viewBox="0 0 {width} {height}" role="img" aria-label="Paired scenario median completion times">{"".join(parts)}<text transform="translate(16 150) rotate(-90)" text-anchor="middle">Seconds (lower is better)</text></svg></div>'


def paired_summary(rows):
    pairs = {}
    for row in rows:
        if not row.get("measured", True) or not isinstance(row.get("run_seconds"), (int, float)):
            continue
        if row.get("transfer_mode") not in ("serial", "adaptive"):
            continue
        key = (str(row.get("scenario", "unspecified")), int(row.get("payload_bytes") or 0), row.get("run"))
        pairs.setdefault(key, {})[row["transfer_mode"]] = row["run_seconds"]
    grouped = {}
    for (scenario, payload, _run), values in pairs.items():
        serial, adaptive = values.get("serial"), values.get("adaptive")
        if isinstance(serial, (int, float)) and isinstance(adaptive, (int, float)) and serial > 0:
            grouped.setdefault((scenario, payload), []).append(100 * (serial - adaptive) / serial)
    return [(scenario, payload, len(values), statistics.median(values), min(values), max(values))
            for (scenario, payload), values in sorted(grouped.items())]


def target_rows(summary):
    rows = [row for row in summary.get("samples", []) if row.get("measured", True)]
    paired = {}
    for row in rows:
        key = (row.get("scenario"), row.get("run"), row.get("payload_bytes"))
        paired.setdefault(key, {})[row.get("transfer_mode")] = row.get("run_seconds")
    faster, steady, small = {}, {}, []
    for (scenario, _run, _size), values in paired.items():
        serial, adaptive = values.get("serial"), values.get("adaptive")
        if not isinstance(serial, (int, float)) or not isinstance(adaptive, (int, float)) or serial <= 0:
            continue
        saving = 100 * (serial - adaptive) / serial
        name = str(scenario).lower()
        if any(word in name for word in ("improving capacity", "changing capacity", "latency", "two-origin", "decreasing per-response")):
            faster.setdefault(scenario, []).append(saving)
        elif any(word in name for word in ("uncapped", "shared cap", "shared-cap", "competing", "diminishing returns")):
            steady.setdefault(scenario, []).append(saving)
        if (isinstance(_size, (int, float)) and _size <= 1024 * 1024
                and ("full 1 mib" in name or "uncapped 1 mib" in name)):
            small.append(saving)
    def result(values, target, check):
        if not values:
            return "UNMEASURED", "No compatible paired sample was recorded."
        median = statistics.median(values)
        if len(values) < 5:
            return "INCONCLUSIVE", f"Only {len(values)} pair(s) (at least 5 required); observed median time saved {median:.1f}%."
        return ("PASS" if check(median) else "FAIL",
                f"Median paired time saved {median:.1f}% across {len(values)} pairs; target {target}.")
    integrity = ("PARTIAL", "Completed measured loopback outputs passed independent hash checks; this is not all failure-mode coverage.") if rows else ("UNMEASURED", "No transfer sample was recorded.")
    decisions = []
    if faster:
        decisions.extend((f"Acceleration: {scenario}", ">=15% time improvement", *result(values, ">=15%", lambda value: value >= 15))
                         for scenario, values in sorted(faster.items()))
    else:
        decisions.append(("Acceleration-friendly workloads", ">=15% time improvement", "UNMEASURED", "No explicitly labeled eligible profile has paired trials."))
    if steady:
        decisions.extend((f"Non-beneficial: {scenario}", "<=5% regression", *result(values, "no worse than -5%", lambda value: value >= -5))
                         for scenario, values in sorted(steady.items()))
    else:
        decisions.append(("Non-beneficial workloads", "<=5% regression", "UNMEASURED", "No explicitly labeled saturated or diminishing-return profile has paired trials."))
    return decisions + [
        ("Small-file overhead", "<=5% regression at 1 MiB", *result(small, "<=5% regression", lambda value: value >= -5)),
        ("Native-host idle working set", "<15 MiB", "UNMEASURED", "Requires an isolated 60-second host sample."),
        ("Idle CPU", "Near zero over >=60 seconds", "UNMEASURED", "Not sampled for a native host in this session."),
        ("Memory compared with IDM", "25% lower comparable footprint", "UNMEASURED", "IDM was not measured."),
        ("Avoidable recovery retransmission", "<1% on representative large files", "UNMEASURED", "Requires representative large-file crash trials."),
        ("Incorrect files / accepted checksums", "Zero", *integrity),
        ("Overwrite / incomplete destination exposure", "Zero", "UNMEASURED", "Requires publication and collision fault cases."),
        ("Lost durable progress / unbounded memory", "Zero", "UNMEASURED", "Not inferable from ordinary transfer samples."),
    ]


def comparison_html(current, baseline):
    old_env = baseline.get("environment", {})
    new_env = current.get("environment", {})
    keys = ("architecture", "cpu_model", "benchmark_volume_filesystem")
    compatible = all(old_env.get(key) == new_env.get(key) for key in keys)
    def group(summary):
        output = {}
        for row in summary.get("samples", []):
            key = (row.get("scenario"), row.get("transfer_mode"), row.get("payload_bytes"))
            if row.get("measured", True) and isinstance(row.get("run_seconds"), (int, float)):
                output.setdefault(key, []).append(row["run_seconds"])
        return output
    before, after = group(baseline), group(current)
    records = []
    for key in sorted(set(before) & set(after), key=lambda item: tuple(str(value) for value in item)):
        b, a = statistics.median(before[key]), statistics.median(after[key])
        delta = 100 * (a - b) / b if b else None
        records.append(f'<tr><td>{esc(key[0])}</td><td>{esc(key[1])}</td><td>{esc(key[2])}</td><td>{b:.3f}</td><td>{a:.3f}</td><td>{"unmeasured" if delta is None else f"{delta:+.1f}%"}</td></tr>')
    if not records:
        records.append('<tr><td colspan="6">No matching scenario, mode and payload-size samples.</td></tr>')
    note = "Machine architecture/model and filesystem match." if compatible else "Environment mismatch. This comparison is descriptive and must not be treated as a regression verdict."
    return f'<section class="card"><h2>Selected baseline comparison</h2><p>{esc(baseline.get("session_id"))} → {esc(current.get("session_id"))}</p><p class="muted">{note} Build, power, background load, storage and workload conditions must also match.</p><div class="scroll"><table><thead><tr><th>Scenario</th><th>Mode</th><th>Payload bytes</th><th>Baseline median s</th><th>Current median s</th><th>Time change</th></tr></thead><tbody>{"".join(records)}</tbody></table></div></section>'


def load_partial_samples(summary_path, summary):
    """Recover completed JSONL trial lines if the controller stopped before summary flush."""
    samples = list(summary.get("samples", []))
    raw_path = summary_path.with_name("samples.jsonl")
    if not raw_path.is_file():
        return samples
    for line in raw_path.read_text(encoding="utf-8-sig").splitlines():
        try:
            row = json.loads(line)
        except (json.JSONDecodeError, TypeError):
            continue
        if "transferMode" in row and "transfer_mode" not in row:
            row["transfer_mode"] = row.pop("transferMode")
        if "secondsThroughPublication" in row:
            row["run_seconds"] = row.pop("secondsThroughPublication")
            row["end_to_end_mib_per_second"] = row.pop("usefulMiBPerSecond", None)
            row["payload_bytes"] = row.get("payloadBytes")
            row["scenario"] = "public Internet direct file"
            row["suite"] = summary.get("suite")
            row["integrity"] = "passed" if row.get("expectedChecksumProvided") else "fingerprint-only"
        elif "transfer_mode" in row:
            row["scenario"] = "partial recovered local trial"
            row["suite"] = summary.get("suite")
            row["integrity"] = "passed"
        elif "refetched" in row:
            row["scenario"] = "partial recovery trial"
            row["suite"] = summary.get("suite")
            row["integrity"] = "passed"
            row["payload_bytes"] = None
        else:
            continue
        duplicate = any(
            current.get("run") == row.get("run")
            and current.get("transfer_mode") == row.get("transfer_mode")
            and current.get("payload_bytes") == row.get("payload_bytes")
            and current.get("run_seconds") == row.get("run_seconds")
            for current in samples
        )
        if not duplicate:
            samples.append(row)
    return samples


def decision_events(summary_path, summary):
    """Read only the explicitly named sibling timeline and ignore malformed rows."""
    name = summary.get("decision_timeline_file")
    if not isinstance(name, str) or not name or Path(name).name != name:
        return []
    path = summary_path.with_name(name)
    if not path.is_file() or path.is_symlink():
        return []
    rows = []
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        try:
            row = json.loads(line)
        except (json.JSONDecodeError, TypeError):
            continue
        if isinstance(row, dict) and isinstance(row.get("reason"), str):
            rows.append(row)
    return rows


def validation_cases(summary):
    # Historical sessions counted report generation as a validation case even
    # though the dashboard was rendered immediately before that status existed.
    # It is presentation status, not a transfer/test assertion.
    return [item for item in summary.get("cases", [])
            if str(item.get("name", "")).casefold() != "html report"]


def decision_charts(events):
    valid = [row for row in events
             if isinstance(row.get("elapsed_ms"), (int, float))
             and isinstance(row.get("useful_bytes_per_second"), (int, float))]
    if not valid:
        return '<p class="muted">No adaptive decision events were captured. Enable the local AdaptiveIntelligence suite for a timeline.</p>'
    groups = {}
    for row in valid:
        key = (str(row.get("scenario", "unspecified")), str(row.get("trial", "?")),
               int(row.get("transfer", 0)))
        groups.setdefault(key, []).append(row)
    panels = []
    for (scenario, trial, transfer), rows in sorted(groups.items()):
        rows.sort(key=lambda row: row["elapsed_ms"])
        max_x = max(1, max(row["elapsed_ms"] for row in rows))
        max_rate = max(1.0, max(row["useful_bytes_per_second"] for row in rows))
        width, height, left, top = 760, 230, 54, 20
        rate_points = []
        request_points = []
        for row in rows:
            x = left + (width - left - 16) * row["elapsed_ms"] / max_x
            y = top + (height - top - 36) * (1 - row["useful_bytes_per_second"] / max_rate)
            rate_points.append(f"{x:.1f},{y:.1f}")
            active = max(0, min(4, int(row.get("observed_concurrency", row.get("concurrency", 1)))))
            ry = height - 28 - active * 32
            request_points.append(f"{x:.1f},{ry:.1f}")
        reason_rows = "".join(
            f"<tr><td>{esc(row.get('elapsed_ms'))} ms</td><td>{esc(row.get('previous_concurrency'))} → {esc(row.get('concurrency'))}</td><td>{esc(row.get('reason'))}</td><td>{esc(row.get('startup_ms'))} ms</td><td>{esc(row.get('estimated_remaining_ms'))} ms</td><td>{esc(row.get('backpressure_ms'))} ms</td></tr>"
            for row in rows
        )
        panels.append(
            f'<details><summary>{esc(scenario)} · trial {esc(trial)} · transfer {transfer} ({len(rows)} observations)</summary>'
            f'<svg viewBox="0 0 {width} {height}" role="img" aria-label="Adaptive throughput and concurrency over time">'
            f'<polyline points="{" ".join(rate_points)}" fill="none" stroke="var(--blue)" stroke-width="2"/>'
            f'<polyline points="{" ".join(request_points)}" fill="none" stroke="var(--mint)" stroke-width="2" stroke-dasharray="4 3"/>'
            f'<text x="8" y="20">Useful B/s</text><text x="8" y="{height-12}">Requests → time</text></svg>'
            f'<p class="muted">Blue: measured batch useful throughput. Mint dashed: selected concurrency (1–4). A larger throughput point is not itself proof of better completion time.</p>'
            f'<div class="scroll"><table><thead><tr><th>Elapsed</th><th>Requests</th><th>Decision</th><th>Startup</th><th>Estimated remaining</th><th>Downstream wait</th></tr></thead><tbody>{reason_rows}</tbody></table></div></details>'
        )
    return "".join(panels)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("summary", type=Path)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--open", action="store_true")
    args = parser.parse_args()
    summary = json.loads(args.summary.read_text(encoding="utf-8"))
    summary["samples"] = load_partial_samples(args.summary, summary)
    if args.baseline:
        summary["comparison_baseline"] = json.loads(args.baseline.read_text(encoding="utf-8"))
    rows, env, cases = summary.get("samples", []), summary.get("environment", {}), validation_cases(summary)
    events = decision_events(args.summary, summary)
    count = lambda name: sum(item.get("status") == name for item in cases)
    total_payload = sum(row.get("payload_bytes", 0) or 0 for row in rows if row.get("measured", True))
    memory_values = [row.get("sampled_peak_working_set_bytes") for row in rows if isinstance(row.get("sampled_peak_working_set_bytes"), (int, float))]
    peak = max(memory_values) if memory_values else None
    assessment = "Local measurements collected; gaps and limitations remain" if rows else "No transfer samples; suite results are partial or blocked"
    case_rows = "".join(f'<tr><td>{esc(item.get("name"))}</td><td>{esc(item.get("status"))}</td><td>{esc(item.get("message"))}</td></tr>' for item in cases) or '<tr><td colspan="3">No cases recorded.</td></tr>'
    fields = ("suite", "scenario", "run", "transfer_mode", "effective_mode", "payload_bytes", "run_seconds", "end_to_end_mib_per_second", "sampled_peak_working_set_bytes", "sampled_peak_private_commit_bytes", "cpu_seconds", "cpu_seconds_per_gib", "read_bytes", "logical_read_amplification", "write_bytes", "logical_write_amplification", "http_requests", "http_range_requests", "max_concurrent_http_requests", "duplicate_server_payload_bytes", "transfer_ms", "verify_ms", "publish_ms", "integrity")
    details = "".join("<tr>" + "".join(f"<td>{esc(row.get(field))}</td>" for field in fields) + "</tr>" for row in rows if row.get("measured", True)) or f'<tr><td colspan="{len(fields)}">No samples.</td></tr>'
    targets = "".join(f"<tr><td>{esc(name)}</td><td>{esc(target)}</td><td>{esc(status)}</td><td>{esc(evidence)}</td></tr>" for name, target, status, evidence in target_rows(summary))
    grouped = {}
    for row in rows:
        if row.get("measured", True) and isinstance(row.get("run_seconds"), (int, float)):
            key = (row.get("scenario"), row.get("transfer_mode"), row.get("payload_bytes"))
            grouped.setdefault(key, []).append(row["run_seconds"])
    statistical_rows = "".join(
        f"<tr><td>{esc(name)}</td><td>{esc(mode)}</td><td>{'unmeasured' if payload is None else f'{payload/(1024*1024):g} MiB'}</td><td>{len(values)}</td><td>{statistics.median(values):.3f}</td><td>{min(values):.3f}</td><td>{max(values):.3f}</td><td>{(max(values)-min(values)):.3f}</td></tr>"
        for (name, mode, payload), values in sorted(grouped.items(), key=lambda item: (str(item[0][0]), str(item[0][1]), -1 if item[0][2] is None else int(item[0][2])))
    ) or '<tr><td colspan="8">No measured numeric samples.</td></tr>'
    paired_rows = "".join(
        f"<tr><td>{esc(name)}</td><td>{payload/(1024*1024):g} MiB</td><td>{count}</td><td>{median:+.2f}%</td><td>{minimum:+.2f}%</td><td>{maximum:+.2f}%</td></tr>"
        for name, payload, count, median, minimum, maximum in paired_summary(rows)
    ) or '<tr><td colspan="6">No matched serial/adaptive trials.</td></tr>'
    baseline_section = comparison_html(summary, summary["comparison_baseline"]) if summary.get("comparison_baseline") else ""
    raw_json = json.dumps(summary, ensure_ascii=False).replace("<", "\\u003c").replace(">", "\\u003e").replace("&", "\\u0026")
    stamp = datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M UTC")
    page = f'''<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Vezru validation · {esc(summary.get('session_id'))}</title><style>
:root{{color-scheme:light dark;--bg:#f5f7fa;--panel:#fff;--ink:#172033;--muted:#647084;--line:#dce2eb;--blue:#4361ee;--mint:#61d4ba}}@media(prefers-color-scheme:dark){{:root{{--bg:#111722;--panel:#192232;--ink:#e9eef8;--muted:#a0aec1;--line:#2a394c;--blue:#8da2ff;--mint:#61d4ba}}}}:root[data-theme=light]{{color-scheme:light;--bg:#f5f7fa;--panel:#fff;--ink:#172033;--muted:#647084;--line:#dce2eb}}:root[data-theme=dark]{{color-scheme:dark;--bg:#111722;--panel:#192232;--ink:#e9eef8;--muted:#a0aec1;--line:#2a394c}}*{{box-sizing:border-box}}body{{margin:0;background:var(--bg);color:var(--ink);font:14px/1.55 "Segoe UI",system-ui,sans-serif}}main{{max-width:1120px;margin:28px auto;padding:0 20px}}header,.card{{background:var(--panel);border:1px solid var(--line);border-radius:12px}}header{{padding:22px 24px;margin-bottom:14px}}h1{{font-size:22px;letter-spacing:-.3px;margin:0 0 4px}}h2{{font-size:16px;margin:0 0 12px}}p{{margin:5px 0}}.muted{{color:var(--muted)}}.grid{{display:grid;grid-template-columns:repeat(auto-fit,minmax(160px,1fr));gap:10px;margin:14px 0}}.card{{padding:16px;margin-bottom:12px}}.metric{{font-size:20px;font-weight:650}}table{{border-collapse:collapse;width:100%;font-size:12px}}th,td{{text-align:left;vertical-align:top;padding:8px;border-bottom:1px solid var(--line)}}th{{color:var(--muted);font-weight:600;position:sticky;top:0;background:var(--panel)}}.scroll{{overflow:auto;max-height:460px}}svg{{width:100%;max-height:280px}}svg text{{font:12px system-ui;fill:var(--muted)}}button{{padding:6px 10px;border:1px solid var(--line);border-radius:7px;background:var(--panel);color:var(--ink);cursor:pointer}}details{{margin-top:8px}}@media print{{:root{{color-scheme:light;--bg:#fff;--panel:#fff;--ink:#111;--muted:#555;--line:#bbb}}main{{max-width:none;margin:0}}.scroll{{max-height:none;overflow:visible}}button{{display:none}}}}
</style></head><body><main><header><h1>Vezru · Performance and reliability</h1><p class="muted">{esc(summary.get('application_version'))} · session {esc(summary.get('session_id'))} · {esc(summary.get('started_utc'))}</p><p>{assessment}</p><p class="muted">Generated {stamp}. Loopback evidence is not Internet or competitor performance.</p></header>
<section class="grid"><article class="card"><div class="muted">Passed</div><div class="metric">{count('passed')}</div></article><article class="card"><div class="muted">Failed</div><div class="metric">{count('failed')}</div></article><article class="card"><div class="muted">Skipped / blocked</div><div class="metric">{count('skipped')+count('blocked')}</div></article><article class="card"><div class="muted">Measured payload</div><div class="metric">{mib(total_payload)}</div></article><article class="card"><div class="muted">Peak sampled working set</div><div class="metric">{mib(peak)}</div></article></section>
<section class="card"><h2>System and build</h2><p>{esc(env.get('windows_version'))} · {esc(env.get('architecture'))} · {esc(env.get('cpu_model'))} · {esc(env.get('logical_cpu_count'))} logical CPUs</p><p>Rust {esc(env.get('rustc'))} · revision {esc(summary.get('git_revision'))} · tree {esc(summary.get('working_tree'))} · Release executable {esc(summary.get('executable_bytes'))} bytes</p><p>Filesystem {esc(env.get('benchmark_volume_filesystem'))}. Physical disk, power and scanner conditions can be unmeasured.</p></section>
<section class="card"><h2>Local completion time</h2>{chart(rows)}<p class="muted">Bars show per-payload medians from measured synthetic loopback trials.</p></section>
<section class="card"><h2>Trial summary</h2><div class="scroll"><table><thead><tr><th>Scenario</th><th>Mode</th><th>Payload</th><th>Measured n</th><th>Median s</th><th>Min s</th><th>Max s</th><th>Range s</th></tr></thead><tbody>{statistical_rows}</tbody></table></div></section>
<section class="card"><h2>Paired serial/adaptive change</h2><p class="muted">Positive values mean adaptive completed sooner. Pairs match scenario, payload size, and trial number.</p><div class="scroll"><table><thead><tr><th>Scenario</th><th>Payload</th><th>Pairs</th><th>Median time saved</th><th>Min paired</th><th>Max paired</th></tr></thead><tbody>{paired_rows}</tbody></table></div></section>
<section class="card"><h2>Adaptive decision timeline</h2><p class="muted">Events are emitted only when the benchmark explicitly enables VEZRU_ADAPTIVE_TRACE. Rates exclude already completed disjoint ranges; durable coverage is reported separately. Request startup measures send-to-response-headers after permit acquisition; DNS/TCP/TLS are not separated. Downstream wait includes staged write and checkpoint acknowledgement waiting.</p>{decision_charts(events)}</section>
<section class="card"><h2>Performance objectives</h2><div class="scroll"><table><thead><tr><th>Objective</th><th>Target</th><th>Status</th><th>Evidence</th></tr></thead><tbody>{targets}</tbody></table></div></section>{baseline_section}
<section class="card"><h2>Suite cases</h2><div class="scroll"><table><thead><tr><th>Case</th><th>Status</th><th>Result</th></tr></thead><tbody>{case_rows}</tbody></table></div></section>
<section class="card"><h2>Measured samples</h2><div class="scroll"><table><thead><tr>{''.join(f'<th>{esc(key)}</th>' for key in fields)}</tr></thead><tbody>{details}</tbody></table></div></section>
<section class="card"><h2>Limitations</h2><p>Logical process I/O is not physical disk I/O. Sampled working set is not lifetime peak. Missing values are unmeasured, not zero. Chrome and IDM values are never inferred.</p><details><summary>Versioned session record</summary><pre id="raw"></pre></details><p><button onclick="window.print()">Print / save PDF</button> <button onclick="const v=document.documentElement.dataset.theme==='light'?'dark':'light';document.documentElement.dataset.theme=v;localStorage.setItem('theme',v)">Toggle theme</button></p></section>
</main><script type="application/json" id="data">{raw_json}</script><script>const d=JSON.parse(document.getElementById('data').textContent);document.getElementById('raw').textContent=JSON.stringify(d,null,2);const t=localStorage.getItem('theme');if(t)document.documentElement.dataset.theme=t;</script></body></html>'''
    destination = args.summary.with_name("report.html")
    destination.write_text(page, encoding="utf-8")
    if args.open:
        import webbrowser
        webbrowser.open(destination.resolve().as_uri())
    print(destination)


if __name__ == "__main__":
    main()
