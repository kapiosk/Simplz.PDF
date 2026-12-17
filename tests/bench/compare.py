"""Compare two benchmark reports: python compare.py results/python.json results/rust.json"""

import json
import sys


def load(path):
    with open(path) as f:
        return json.load(f)


def ratio(a, b, higher_is_better):
    if not a or not b:
        return ""
    r = b / a if higher_is_better else a / b
    return f"{r:.2f}x"


def main(a_path, b_path, out=None):
    a, b = load(a_path), load(b_path)
    la, lb = a["label"], b["label"]
    lines = [f"# Benchmark: {la} vs {lb}", "", f"{a['duration_s']:.0f}s per scenario; ratio > 1 means {lb} is better.", ""]

    lines += ["## Container", "", f"| metric | {la} | {lb} | {lb} better by |", "|---|---:|---:|---:|"]
    for key, label in [
        ("image_size_mb", "image size (MiB)"),
        ("health_s", "cold start to /health (s)"),
        ("first_pdf_s", "cold start to first PDF (s)"),
        ("idle_mem_after_first_pdf_mb", "idle memory after first PDF (MiB)"),
        ("mem_after_load_mb", "memory after load run (MiB)"),
    ]:
        va, vb = a["container"].get(key), b["container"].get(key)
        if va is None or vb is None:
            continue
        lines.append(f"| {label} | {va:.2f} | {vb:.2f} | {ratio(va, vb, False)} |")

    lines += [
        "",
        "## Load",
        "",
        f"| scenario | c | req/s {la} | req/s {lb} | rps ratio | p50 {la} | p50 {lb} | p95 {la} | p95 {lb} | p95 ratio | peak MiB {la} | peak MiB {lb} | errors {la}/{lb} |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    rb = {(r["scenario"], r["concurrency"]): r for r in b["results"]}
    for ra in a["results"]:
        r2 = rb.get((ra["scenario"], ra["concurrency"]))
        if not r2:
            continue
        lines.append(
            f"| {ra['scenario']} | {ra['concurrency']} | {ra['rps']:.1f} | {r2['rps']:.1f} | {ratio(ra['rps'], r2['rps'], True)} "
            f"| {ra['p50_ms']:.1f} | {r2['p50_ms']:.1f} | {ra['p95_ms']:.1f} | {r2['p95_ms']:.1f} | {ratio(ra['p95_ms'], r2['p95_ms'], False)} "
            f"| {ra.get('peak_mem_mb', 0):.0f} | {r2.get('peak_mem_mb', 0):.0f} | {ra['errors']}/{r2['errors']} |"
        )

    text = "\n".join(lines) + "\n"
    print(text)
    if out:
        with open(out, "w") as f:
            f.write(text)


if __name__ == "__main__":
    main(*sys.argv[1:])
