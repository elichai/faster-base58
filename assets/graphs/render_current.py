#!/usr/bin/env python3
"""Render public linear latency figures and tables from measurement CSVs; never run benchmarks.

--data takes scripts/public_bench.py CSVs. --sizes takes PLATFORM[+cache]=sizes.csv
from scripts/code_size.py cohorts that include the empty probe. Uses only the Python
standard library and writes only to a new directory.
"""
import argparse
import html
import math
from pathlib import Path

from current import PLATFORMS, duration, payload, read, size_deltas, tables, timing_cells

MAX_BYTES = 131072  # 128 KiB linear window (2x the 64 KiB comparator limit)
COMPARATOR_LIMIT_BYTES = 65536
X_TICKS = [0, 32768, 65536, 98304, 131072]

# Legend & curve styling; five8 is fixed 32/64 B and sits at the origin on 0-128 KiB.
PLOT_SERIES = [
    ('auto', 'default', 'Auto (O(n log² n))', '#1665ad'),
    ('auto', 'cache', 'Auto + cache (O(n log² n))', '#8057ae'),
    ('no-alloc', 'default', 'No allocation (O(n²))', '#d68a19'),
    ('bs58', 'default', 'bs58 (O(n²))', '#454b54'),
]


def _esc(text):
    return html.escape(text, quote=True)


def _nice_max(value, target_ticks=5):
    if value <= 0:
        return 1.0, [0.0, 1.0]
    raw_step = value / target_ticks
    mag = 10 ** math.floor(math.log10(raw_step))
    norm = raw_step / mag
    step = next((m * mag for m in (1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0) if m >= norm), 10.0 * mag)
    top = math.ceil((value * 1.06) / step) * step
    ticks = []
    index = 0
    while index * step <= top + 1e-9:
        ticks.append(index * step)
        index += 1
    return top, ticks


def _y_unit(max_ns):
    if max_ns >= 1e9:
        return 1e9, 's'
    if max_ns >= 1e6:
        return 1e6, 'ms'
    if max_ns >= 1e3:
        return 1e3, 'µs'
    return 1.0, 'ns'


def render_platform_svg(platform, title, measured):
    """Build a standalone 0-128 KiB linear latency SVG for one measured platform."""
    width, height = 960, 444
    svg_title = f'Base58 conversion latency (0 – 128 KiB linear): {title}'
    parts = [
        '<?xml version="1.0" encoding="utf-8"?>',
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
        f'viewBox="0 0 {width} {height}" role="img" aria-label="{_esc(svg_title)}">',
        f'<title>{_esc(svg_title)}</title>',
        '<style>',
        "text { font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', 'DejaVu Sans', Helvetica, Arial, sans-serif; fill: #1f2328; }",
        '.title { font-size: 16px; font-weight: 700; }',
        '.subtitle { font-size: 11px; fill: #57606a; }',
        '.panel-title { font-size: 12.5px; font-weight: 700; fill: #1f2328; }',
        '.axis-label { font-size: 10px; fill: #57606a; }',
        '.tick { font-size: 9.5px; fill: #57606a; }',
        '.val { font-size: 9.5px; font-weight: 600; }',
        '.val-muted { font-size: 9px; fill: #57606a; }',
        '.legend { font-size: 10.5px; fill: #24292f; }',
        '.foot { font-size: 9.5px; fill: #57606a; }',
        '</style>',
        f'<rect x="0" y="0" width="{width}" height="{height}" fill="#ffffff" rx="6"/>',
        f'<text x="24" y="30" class="title">Base58 conversion latency (linear, 0 – 128 KiB) · {_esc(title)}</text>',
        '<text x="24" y="47" class="subtitle">Linear payload size (0 – 128 KiB) × linear conversion time (lower is faster) · '
        'bs58 and No allocation measured through 64 KiB</text>',
    ]

    # Index points up to MAX_BYTES by (backend, cache, operation, size)
    by_key = {}
    sizes_in_window = set()
    for row in measured:
        size = int(row['decoded_bytes'])
        if 0 <= size <= MAX_BYTES:
            by_key[(row['backend'], row['cache'], row['operation'], size)] = (
                float(row['warm_ns']), float(row['process_min_ns']), float(row['process_max_ns'])
            )
            sizes_in_window.add(size)
    ordered_sizes = sorted(sizes_in_window)

    # Centered legend of present series
    present_legend = [
        item for item in PLOT_SERIES
        if any((item[0], item[1], op, sz) in by_key for op in ('encode', 'decode') for sz in ordered_sizes)
    ]
    gap, swatch = 22, 11
    widths = [swatch + 6 + len(label) * 6.2 for _, _, label, _ in present_legend]
    lx = width / 2 - (sum(widths) + gap * max(len(widths) - 1, 0)) / 2
    for (_, _, label, color), item_w in zip(present_legend, widths):
        parts.append(f'<rect x="{lx:.1f}" y="61.5" width="{swatch}" height="9" rx="2" fill="{color}"/>')
        parts.append(f'<text x="{lx + swatch + 6:.1f}" y="70" class="legend">{_esc(label)}</text>')
        lx += item_w + gap

    col_x = [74, 534]
    panel_w, panel_y, panel_h = 398, 106, 248

    parts.append('<defs>')
    for idx, px in enumerate(col_x):
        parts.append(f'<clipPath id="clip-{platform}-{idx}"><rect x="{px}" y="{panel_y}" width="{panel_w}" height="{panel_h}"/></clipPath>')
    parts.append('</defs>')

    for idx, (operation, op_title) in enumerate([('encode', 'Encode'), ('decode', 'Decode')]):
        px = col_x[idx]
        # Frame Y to Auto, Auto + cache, and No allocation so quadratic vs O(n log² n) fills the plot cleanly.
        y_candidates = [
            by_key[(backend, policy, operation, size)][2]
            for backend, policy, _, _ in PLOT_SERIES
            if backend != 'bs58'
            for size in ordered_sizes
            if (backend, policy, operation, size) in by_key
        ]
        if not y_candidates:
            y_candidates = [
                by_key[(backend, policy, operation, size)][2]
                for backend, policy, _, _ in PLOT_SERIES
                for size in ordered_sizes
                if (backend, policy, operation, size) in by_key
            ]
        max_ns = max(y_candidates, default=1.0)
        y_scale, y_unit = _y_unit(max_ns)
        ymax_u, y_ticks = _nice_max(max_ns / y_scale, target_ticks=5)
        ymax_ns = ymax_u * y_scale

        parts.append(f'<text x="{px}" y="{panel_y - 10}" class="panel-title">{op_title}</text>')
        parts.append(f'<text x="{px + panel_w}" y="{panel_y - 10}" text-anchor="end" class="axis-label">Time ({y_unit}) · lower is faster</text>')
        parts.append(f'<rect x="{px}" y="{panel_y}" width="{panel_w}" height="{panel_h}" fill="#fbfcfd" stroke="#d8dee4" stroke-width="1"/>')

        # Y gridlines & ticks
        for tick in y_ticks:
            gy = panel_y + panel_h - (tick / ymax_u) * panel_h
            stroke = '#cfd7df' if tick == 0 else '#eaeef2'
            parts.append(f'<line x1="{px}" y1="{gy:.1f}" x2="{px + panel_w}" y2="{gy:.1f}" stroke="{stroke}" stroke-width="0.9"/>')
            tick_label = f'{tick:g} {y_unit}' if tick == y_ticks[-1] else f'{tick:g}'
            parts.append(f'<text x="{px - 7}" y="{gy + 3.5:.1f}" text-anchor="end" class="tick">{tick_label}</text>')

        # X gridlines & ticks
        for xt in X_TICKS:
            gx = px + (xt / MAX_BYTES) * panel_w
            parts.append(f'<line x1="{gx:.1f}" y1="{panel_y}" x2="{gx:.1f}" y2="{panel_y + panel_h}" stroke="#f0f3f6" stroke-width="0.8"/>')
            xlabel = '0' if xt == 0 else payload(xt)
            parts.append(f'<text x="{gx:.1f}" y="{panel_y + panel_h + 15}" text-anchor="middle" class="tick">{xlabel}</text>')
        parts.append(f'<text x="{px + panel_w / 2:.1f}" y="{panel_y + panel_h + 31}" text-anchor="middle" class="axis-label">Decoded payload size (linear, 0 – 128 KiB)</text>')

        # Highlight 0-64 KiB comparator band
        band_w = (COMPARATOR_LIMIT_BYTES / MAX_BYTES) * panel_w
        parts.append(f'<rect x="{px}" y="{panel_y}" width="{band_w:.1f}" height="{panel_h}" fill="#f6f8fa" opacity="0.85"/>')
        parts.append(f'<line x1="{px + band_w:.1f}" y1="{panel_y}" x2="{px + band_w:.1f}" y2="{panel_y + panel_h}" stroke="#d0d7de" stroke-width="0.8" stroke-dasharray="3,2"/>')

        parts.append(f'<g clip-path="url(#clip-{platform}-{idx})">')
        # Soft fill between No allocation and Auto to emphasize quadratic vs O(n log² n) divergence
        na_pts = [
            (px + (s / MAX_BYTES) * panel_w, panel_y + panel_h - (by_key[('no-alloc', 'default', operation, s)][0] / ymax_ns) * panel_h)
            for s in ordered_sizes if ('no-alloc', 'default', operation, s) in by_key
        ]
        au_pts_64 = [
            (px + (s / MAX_BYTES) * panel_w, panel_y + panel_h - (by_key[('auto', 'default', operation, s)][0] / ymax_ns) * panel_h)
            for s in ordered_sizes if ('auto', 'default', operation, s) in by_key and s <= COMPARATOR_LIMIT_BYTES
        ]
        if na_pts and au_pts_64:
            polygon = ' '.join(f'{x:.1f},{y:.1f}' for x, y in na_pts) + ' ' + ' '.join(f'{x:.1f},{y:.1f}' for x, y in reversed(au_pts_64))
            parts.append(f'<polygon points="{polygon}" fill="#d68a19" fill-opacity="0.10"/>')

        # Draw bs58 & No allocation first so Auto curves stay cleanly on top
        for backend, policy, _, color in reversed(PLOT_SERIES):
            pts = []
            for size in ordered_sizes:
                rec = by_key.get((backend, policy, operation, size))
                if rec is not None:
                    x = px + (size / MAX_BYTES) * panel_w
                    y = panel_y + panel_h - (rec[0] / ymax_ns) * panel_h
                    y_lo = panel_y + panel_h - (rec[1] / ymax_ns) * panel_h
                    y_hi = panel_y + panel_h - (rec[2] / ymax_ns) * panel_h
                    pts.append((x, y, y_lo, y_hi))
            if not pts:
                continue
            if len(pts) >= 2:
                path_d = ' '.join(f"{'M' if i == 0 else 'L'}{x:.1f},{y:.1f}" for i, (x, y, _, _) in enumerate(pts))
                parts.append(f'<path d="{path_d}" fill="none" stroke="{color}" stroke-width="2.0" stroke-linejoin="round"/>')
            for x, y, y_lo, y_hi in pts:
                if y < panel_y - 20:
                    continue
                if abs(y_hi - y_lo) >= 1.5:
                    parts.append(f'<line x1="{x:.1f}" y1="{y_lo:.1f}" x2="{x:.1f}" y2="{y_hi:.1f}" stroke="{color}" stroke-width="1" opacity="0.4"/>')
                parts.append(f'<circle cx="{x:.1f}" cy="{y:.1f}" r="2.2" fill="{color}"/>')
        parts.append('</g>')

        # Clean curve callouts
        bs_pts = [(s, by_key[('bs58', 'default', operation, s)][0]) for s in ordered_sizes if ('bs58', 'default', operation, s) in by_key]
        if bs_pts:
            exit_s = None
            for (s0, t0), (s1, t1) in zip(bs_pts, bs_pts[1:]):
                if t0 <= ymax_ns < t1:
                    exit_s = s0 + ((ymax_ns - t0) / (t1 - t0)) * (s1 - s0)
                    break
            bs_last_s, bs_last_ns = bs_pts[-1]
            if exit_s is not None:
                ex = px + (exit_s / MAX_BYTES) * panel_w
                exit_label = f'{exit_s / 1024:.1f} KiB' if exit_s >= 1024 else f'{exit_s:.0f} B'
                parts.append(f'<text x="{ex + 10:.1f}" y="{panel_y + 15:.1f}" class="val" fill="#454b54">↑ bs58 (O(n²)) exits ~{exit_label}</text>')
                parts.append(f'<text x="{ex + 19:.1f}" y="{panel_y + 28:.1f}" class="val-muted">reaches {duration(bs_last_ns)} at {payload(bs_last_s)}</text>')

        na_sizes = [s for s in ordered_sizes if ('no-alloc', 'default', operation, s) in by_key]
        if na_sizes:
            na_s = na_sizes[-1]
            na_ns = by_key[('no-alloc', 'default', operation, na_s)][0]
            nx = px + (na_s / MAX_BYTES) * panel_w
            ny = panel_y + panel_h - (na_ns / ymax_ns) * panel_h
            ly = max(panel_y + 44, ny + 2)
            parts.append(f'<line x1="{nx:.1f}" y1="{ny:.1f}" x2="{nx + 12:.1f}" y2="{ly:.1f}" stroke="#d68a19" stroke-width="0.95" opacity="0.85"/>')
            parts.append(f'<text x="{nx + 15:.1f}" y="{ly + 3.5:.1f}" class="val" fill="#b36b00">No allocation (O(n²)): {duration(na_ns)}</text>')
            parts.append(f'<text x="{nx + 15:.1f}" y="{ly + 15.5:.1f}" class="val-muted">at {payload(na_s)}</text>')

        au_sizes = [s for s in ordered_sizes if ('auto', 'default', operation, s) in by_key]
        if au_sizes:
            au_s = au_sizes[-1]
            au_ns = by_key[('auto', 'default', operation, au_s)][0]
            ac_rec = by_key.get(('auto', 'cache', operation, au_s))
            ay = panel_y + panel_h - (au_ns / ymax_ns) * panel_h
            label_y = max(panel_y + 14, ay - 9)
            label_x = px + panel_w - 6 if ay >= panel_y + 24 else px + panel_w - 24
            if ac_rec is not None and abs(ac_rec[0] - au_ns) / au_ns > 0.03:
                au_text = f'Auto (O(n log² n)): {duration(au_ns)} (+cache: {duration(ac_rec[0])}) at {payload(au_s)}'
            else:
                au_text = f'Auto / +cache (O(n log² n)): {duration(au_ns)} at {payload(au_s)}'
            parts.append(f'<text x="{label_x:.1f}" y="{label_y:.1f}" text-anchor="end" class="val" fill="#1665ad">{_esc(au_text)}</text>')

    identity = measured[0]
    copies = int(identity.get('copies') or 1)
    line1 = (
        f"Public API · {identity['measurement_date']} · source {identity['source_commit'][:12]}"
        + (f" · {identity['lto']} LTO" if identity.get('lto') else '')
        + (f" · {identity['wasm_isa']} Wasm" if identity.get('wasm_isa') else '')
        + (f' · medians over {copies} file copies; bars: process range' if copies > 1 else ' · warm medians; bars: process range')
    )
    line2 = (
        ('V8 elapsed time' if platform == 'wasm' else 'Native process CPU time')
        + ' · asymptotic large-input complexities in parentheses · five8 (fixed 32/64 B) and 144 KiB – 4 MiB are in the tables'
    )
    parts.append(f'<text x="{width / 2}" y="{height - 23}" text-anchor="middle" class="foot">{_esc(line1)}</text>')
    parts.append(f'<text x="{width / 2}" y="{height - 9}" text-anchor="middle" class="foot">{_esc(line2)}</text>')
    parts.append('</svg>')
    return '\n'.join(parts) + '\n'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--data', type=Path, nargs='+', required=True, help='public_bench.py CSVs')
    parser.add_argument('--sizes', nargs='+', required=True, metavar='PLATFORM[+cache]=CSV',
                        help='code_size.py sizes.csv per cohort')
    parser.add_argument('--output', type=Path, required=True, help='new empty destination; never overwrite committed files')
    args = parser.parse_args()
    try:
        rows = [row for path in args.data for row in read(path)]
        timing_cells(rows)
        generated_tables = tables(rows, size_deltas(dict(spec.split('=', 1) for spec in args.sizes)))
    except (OSError, ValueError, KeyError) as error:
        parser.exit(1, f'Invalid measurement input: {error}\n')
    destination = args.output.resolve()
    destination.mkdir(parents=True, exist_ok=False)
    for platform, title in PLATFORMS.items():
        measured = [row for row in rows if row['platform'] == platform]
        if not measured:
            continue
        svg = render_platform_svg(platform, title, measured)
        (destination / f'{platform}-public.svg').write_text(svg, encoding='utf-8')
    (destination / 'public-tables.md').write_text(generated_tables, encoding='utf-8')
    print(destination)


if __name__ == '__main__':
    main()
