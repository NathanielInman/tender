"""Build `docs/assets/hero.svg` and expose `draw_drawer(state)` for `dot-files/docs/bar/apps.py`.

Everything above `# ---- end of the panel ----` uses pure Python stdlib so
`apps.py` can load and render Tender's drawer inside the bar tour.
"""

from pathlib import Path

FONT = "JetBrains Mono, DejaVu Sans Mono, Menlo, Consolas, monospace"

PANEL, PANEL_LINE = "#242830", "#3b4252"
WELL, TILE, TILE_LINE = "#161a21", "#2b303a", "#3a4252"
FG, DIM = "#eceff4", "#9aa5b9"
FROST, YELLOW, ORANGE, RED, BLUE = (
    "#88c0d0",
    "#ebcb8b",
    "#d08770",
    "#bf616a",
    "#81a1c1",
)

DRAWER_W, PAD = 388, 14
IW = DRAWER_W - 2 * PAD


def esc(s):
    return str(s).replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def tx(x, y, s, size=12, fill=FG, weight=400, anchor="start", attrs=""):
    extra = f" {attrs}" if attrs else ""
    return (
        f'<text x="{x:.1f}" y="{y:.1f}" font-size="{size}" fill="{fill}" '
        f'font-weight="{weight}" text-anchor="{anchor}"{extra}>{esc(s)}</text>'
    )


def g_spark(cx, cy, fill, s=1.0):
    r = 9.0 * s
    k = 2.6 * s
    d = (
        f"M {cx:.1f} {cy - r:.1f} "
        f"Q {cx:.1f} {cy - k:.1f} {cx + k:.1f} {cy - k:.1f} "
        f"Q {cx + k:.1f} {cy:.1f} {cx + r:.1f} {cy:.1f} "
        f"Q {cx + k:.1f} {cy:.1f} {cx + k:.1f} {cy + k:.1f} "
        f"Q {cx:.1f} {cy + k:.1f} {cx:.1f} {cy + r:.1f} "
        f"Q {cx:.1f} {cy + k:.1f} {cx - k:.1f} {cy + k:.1f} "
        f"Q {cx - k:.1f} {cy:.1f} {cx - r:.1f} {cy:.1f} "
        f"Q {cx - k:.1f} {cy:.1f} {cx - k:.1f} {cy - k:.1f} "
        f"Q {cx:.1f} {cy - k:.1f} {cx:.1f} {cy - r:.1f} Z"
    )
    return f'<path d="{d}" fill="{fill}"/>'


def _chip_style(state):
    if state in ("api", "ledger"):
        return ("PAID API ACTIVE", ORANGE, "rgba(208,135,112,.18)", "rgba(208,135,112,.58)", 118)
    if state == "locked":
        return ("API LOCKED", BLUE, "rgba(129,161,193,.18)", "rgba(129,161,193,.55)", 92)
    return ("ON RESET", YELLOW, "rgba(235,203,139,.14)", "rgba(235,203,139,.45)", 82)


def _draw_overview(o, spots, state, y):
    if state == "api":
        o.append(
            f'<rect x="{PAD}" y="{y}" width="{IW}" height="38" rx="9" '
            f'fill="rgba(208,135,112,.12)" stroke="rgba(208,135,112,.45)"/>'
        )
        o.append(tx(PAD + 10, y + 16, "Paid Gemini API active (NB 2.1):", 11, ORANGE, 700))
        o.append(tx(PAD + 10, y + 30, "spending Prepay ($14.20 / $100).", 11, FG, 400))
        y += 48
    elif state == "locked":
        o.append(
            f'<rect x="{PAD}" y="{y}" width="{IW}" height="28" rx="9" '
            f'fill="rgba(129,161,193,.12)" stroke="rgba(129,161,193,.45)"/>'
        )
        o.append(tx(PAD + 10, y + 18, "Paid API calls are LOCKED by tender.", 11, BLUE, 700))
        y += 38

    # Card 1: Antigravity 5h (NB2 included)
    o.append(
        f'<rect x="{PAD}" y="{y}" width="{IW}" height="68" rx="10" fill="{TILE}" stroke="{TILE_LINE}"/>'
    )
    o.append(tx(PAD + 12, y + 20, "Antigravity 5h (NB2 included)", 11.5, FG, 700))
    o.append(tx(PAD + IW - 12, y + 20, "0 / ~107 left", 11.5, YELLOW, 700, "end"))
    bar_w = IW - 24
    o.append(f'<rect x="{PAD + 12}" y="{y + 30}" width="{bar_w}" height="6" rx="3" fill="{WELL}"/>')
    o.append(tx(PAD + 12, y + 53, "107 used \u00b7 429 QUOTA_EXHAUSTED", 10, DIM))
    o.append(tx(PAD + IW - 12, y + 53, "Resets 13:16 (1h 36m)", 10, DIM, 400, "end"))
    y += 78

    # Card 2: Gemini API Prepay (NB 2.1)
    api_col = ORANGE if state == "api" else FROST
    o.append(
        f'<rect x="{PAD}" y="{y}" width="{IW}" height="68" rx="10" fill="{TILE}" stroke="{TILE_LINE}"/>'
    )
    o.append(tx(PAD + 12, y + 20, "Gemini API Prepay (NB 2.1)", 11.5, FG, 700))
    o.append(tx(PAD + IW - 12, y + 20, "$14.20 / $100", 11.5, api_col, 700, "end"))
    o.append(f'<rect x="{PAD + 12}" y="{y + 30}" width="{bar_w}" height="6" rx="3" fill="{WELL}"/>')
    fill_w = max(8.0, bar_w * 0.142)
    o.append(
        f'<rect x="{PAD + 12}" y="{y + 30}" width="{fill_w:.1f}" height="6" rx="3" fill="{api_col}"/>'
    )
    o.append(tx(PAD + 12, y + 53, "14% used ($85.80 left)", 10, DIM))
    o.append(tx(PAD + IW - 12, y + 53, "~2145 std / ~4290 batch", 10, DIM, 400, "end"))
    y += 78

    # Action row (4 equal buttons)
    gap = 6
    bw = (IW - 3 * gap) / 4
    lock_label = "Unlock API" if state == "locked" else "Lock API"
    buttons = [
        ("lock", lock_label),
        ("topup", "+$25"),
        ("billing", "Billing"),
        ("refresh", "Refresh"),
    ]
    for i, (key, label) in enumerate(buttons):
        bx = PAD + i * (bw + gap)
        if key == "lock" and state == "locked":
            bg, st, fg = "rgba(129,161,193,.18)", BLUE, BLUE
        elif key == "lock" and state == "api":
            bg, st, fg = "rgba(208,135,112,.14)", "rgba(208,135,112,.5)", ORANGE
        else:
            bg, st, fg = TILE, TILE_LINE, FG
        o.append(
            f'<rect x="{bx:.1f}" y="{y}" width="{bw:.1f}" height="28" rx="8" fill="{bg}" stroke="{st}"/>'
        )
        o.append(tx(bx + bw / 2, y + 18, label, 11, fg, 600, "middle"))
        spots[f"action:{key}"] = (bx, y, bw, 28)
    return y + 36


def _draw_ledger(o, y):
    rows = [
        ("everspark-forge", "NB 2.1 \u00b7 1K \u00b7 2094 tok", "$0.0408"),
        ("hero-tileset", "NB 2.1 \u00b7 2K \u00b7 2810 tok", "$0.0810"),
        ("validation-test", "NB 2.1 \u00b7 1K \u00b7 2094 tok", "$0.0408"),
    ]
    for tag, meta, cost in rows:
        o.append(
            f'<rect x="{PAD}" y="{y}" width="{IW}" height="44" rx="9" fill="{TILE}" stroke="{TILE_LINE}"/>'
        )
        o.append(tx(PAD + 12, y + 18, tag, 11.5, FG, 600))
        o.append(tx(PAD + IW - 12, y + 18, cost, 11.5, ORANGE, 700, "end"))
        o.append(tx(PAD + 12, y + 34, meta, 10, DIM))
        y += 50
    o.append(tx(PAD + 2, y + 8, "14 calls in cycle \u00b7 $14.20 spent of $100.00 deposit", 10.5, DIM))
    return y + 18


def draw_drawer(state="api"):
    """Render Tender's drawer in one of: "cooldown", "api", "locked", "ledger"."""
    o, spots = [], {}
    active_tab = "Ledger" if state == "ledger" else "Overview"
    tabs = [("overview", "Overview"), ("ledger", "Ledger")]
    ty = 58
    tw = (IW - 6) / 2
    for i, (key, name) in enumerate(tabs):
        x = PAD + i * (tw + 6)
        if name == active_tab:
            o.append(
                f'<rect x="{x:.1f}" y="{ty}" width="{tw:.1f}" height="24" rx="7" '
                f'fill="{FROST}" fill-opacity=".75"/>'
            )
        o.append(
            tx(
                x + tw / 2,
                ty + 16,
                name,
                11.5,
                WELL if name == active_tab else DIM,
                700 if name == active_tab else 400,
                "middle",
            )
        )
        spots[f"tab:{key}"] = (x, ty, tw, 24)

    y = 94
    end = _draw_ledger(o, y) if state == "ledger" else _draw_overview(o, spots, state, y)
    foot = end + 16
    o.append(tx(PAD, foot, "1-2 tabs \u00b7 l lock API \u00b7 b billing \u00b7 r refresh \u00b7 Esc", 10, DIM))
    h = foot + 14

    chip_txt, chip_fg, chip_bg, chip_bd, cw = _chip_style(state)
    spark_col = chip_fg
    head = [
        f'<rect width="{DRAWER_W}" height="{h}" rx="16" fill="{PANEL}" stroke="{PANEL_LINE}" filter="url(#shadow)"/>',
        g_spark(PAD + 10, 29, spark_col, 1.0),
        tx(PAD + 28, 26, "TENDER", 12, FG, 700, attrs='letter-spacing="2"'),
        tx(PAD + 28, 41, "NB2 included + NB 2.1 Prepay", 10.5, DIM),
        f'<rect x="{PAD + IW - cw}" y="17" width="{cw}" height="20" rx="10" fill="{chip_bg}" stroke="{chip_bd}"/>',
        tx(PAD + IW - cw / 2, 31, chip_txt, 9.5, chip_fg, 700, "middle"),
    ]
    return "".join(head + o), h, spots


def center(spot):
    x, y, w, h = spot
    return (x + w / 2, y + h / 2)


# ---- end of the panel ----
# dot-files' bar hero (docs/bar/apps.py) runs everything above this line
# to draw the panel in its own tour, so keep the panel's code above it.


def main():
    svg_a, h_a, _ = draw_drawer("api")
    svg_b, h_b, _ = draw_drawer("ledger")
    gap = 28
    pad = 24
    w = pad * 2 + DRAWER_W * 2 + gap
    h = pad * 2 + max(h_a, h_b)
    y_b = pad + (max(h_a, h_b) - h_b) / 2
    out = (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" '
        f'viewBox="0 0 {w} {h}" font-family="{esc(FONT)}">\n'
        '  <defs><filter id="shadow" x="-20%" y="-20%" width="140%" height="140%">'
        '<feDropShadow dx="0" dy="10" stdDeviation="14" flood-color="#000" flood-opacity=".5"/>'
        '</filter></defs>\n'
        f'  <rect width="{w}" height="{h}" rx="14" fill="#181c24"/>\n'
        f'  <g transform="translate({pad} {pad})">{svg_a}</g>\n'
        f'  <g transform="translate({pad + DRAWER_W + gap} {y_b:.1f})">{svg_b}</g>\n'
        '</svg>\n'
    )
    target = Path(__file__).with_name("hero.svg")
    target.write_text(out, encoding="utf-8")
    print(f"wrote {target} ({w}x{h})")


if __name__ == "__main__":
    main()
