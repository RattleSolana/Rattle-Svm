"""Draws results.json as an SVG of two bar charts: program size and compute
units, for each program and implementation. Python standard library only.

    python3 chart.py results.json chart.svg
"""

import json
import sys

ORDER = ["rattle", "pinocchio", "native", "anchor"]
LABEL = {"rattle": "Rattle", "pinocchio": "Rust (pinocchio)", "native": "Rust (solana-program)", "anchor": "Anchor"}
COLOR = {"rattle": "#2f9e6e", "pinocchio": "#5b7fd6", "native": "#9a7fd1", "anchor": "#d08a3a"}
PROGRAMS = [("hello", "hello"), ("counter", "counter"), ("amm", "AMM swap")]


def panel(rows, metric, title, x0, y0, w, h):
    out = [f'<text x="{x0}" y="{y0}" class="t">{title}</text>']
    group_h = (h - 30) / len(PROGRAMS)
    bar_h = (group_h - 18) / len(ORDER)
    label_w = 70
    for gi, (key, name) in enumerate(PROGRAMS):
        gy = y0 + 20 + gi * group_h
        values = {r["key"]: r[metric] for r in rows if r["program"] == key}
        top = max(values.values())
        out.append(f'<text x="{x0}" y="{gy + group_h / 2}" class="g">{name}</text>')
        for bi, impl in enumerate(ORDER):
            v = values[impl]
            by = gy + bi * bar_h
            bw = max((w - label_w - 70) * v / top, 1.5)
            out.append(f'<rect x="{x0 + label_w}" y="{by:.1f}" width="{bw:.1f}" height="{bar_h - 3:.1f}" rx="2" fill="{COLOR[impl]}"/>')
            out.append(f'<text x="{x0 + label_w + bw + 5:.1f}" y="{by + bar_h - 6:.1f}" class="v">{v:,.0f}</text>')
    return out


def main(src, dst):
    rows = json.load(open(src))["programs"]
    W, H = 900, 400
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {H}" width="{W}" height="{H}" font-family="system-ui, -apple-system, Segoe UI, sans-serif">',
        "<style>",
        ".bg{fill:#ffffff} .t{font-size:15px;font-weight:600;fill:#1f2328} .g{font-size:13px;fill:#1f2328} .v{font-size:11px;fill:#59636e} .l{font-size:12px;fill:#1f2328}",
        "@media (prefers-color-scheme: dark){.bg{fill:#0d1117} .t,.g,.l{fill:#e6edf3} .v{fill:#9198a1}}",
        "</style>",
        f'<rect class="bg" width="{W}" height="{H}" rx="8"/>',
    ]
    parts += panel(rows, "size", "Program size (bytes, smaller is better)", 20, 34, 430, H - 80)
    parts += panel(rows, "cu", "Compute units per call (smaller is better)", 460, 34, 430, H - 80)
    lx = 20
    for impl in ORDER:
        parts.append(f'<rect x="{lx}" y="{H - 28}" width="12" height="12" rx="2" fill="{COLOR[impl]}"/>')
        parts.append(f'<text x="{lx + 18}" y="{H - 18}" class="l">{LABEL[impl]}</text>')
        lx += 40 + 7.2 * len(LABEL[impl])
    parts.append("</svg>")
    open(dst, "w").write("\n".join(parts) + "\n")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
