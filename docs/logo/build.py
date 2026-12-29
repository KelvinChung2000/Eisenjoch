"""Generate the Eisenjoch logo SVGs in this directory.

An iron viaduct (a Joch is a bridge pier) stands on configured FPGA fabric and
carries a routed net along its deck. Run from the repository root:

    uv run python docs/logo/build.py
"""

from collections.abc import Callable
from pathlib import Path

OUT_DIR = Path(__file__).parent
CELLS_PER_COLUMN = [10, 10, 8, 6, 4, 5, 6, 4, 2, 3, 5, 7, 9, 10, 10]
PIER_COLUMNS = [3, 5, 7, 9, 11]
LIGHT = {"bridge": "#1F2933", "fabric": "#2563EB", "net": "#B7791F"}
DARK = {"bridge": "#E2E8F0", "fabric": "#60A5FA", "net": "#FACC15"}


type Palette = dict[str, str]
type Fill = Callable[[str], str]
"""Paint attributes of the role `bridge`, `fabric`, `net` or `net-line`."""


def x(column: int) -> int:
    return 4 + 8 * column


def top(row: int) -> int:
    return 126 - 8 * row


def is_configured(column: int, row: int) -> bool:
    """The top cell of a column is always on. The others look like configuration bits."""
    is_top = row == CELLS_PER_COLUMN[column]
    return is_top or (column * 7 + row * 13 + column * row) % 5 > 1


def mark(fill: Fill) -> str:
    p = [
        f'<rect x="{x(c)}" y="{top(k)}" width="6" height="6" rx="1.2" {fill("fabric")}'
        f"{'' if is_configured(c, k) else ' fill-opacity=".3"'}/>"
        for c, height in enumerate(CELLS_PER_COLUMN)
        for k in range(1, height + 1)
    ]
    p.append(f'<rect x="4" y="34" width="118" height="12" rx="2" {fill("bridge")}/>')
    p += [
        f'<rect x="{x(c)}" y="44" width="6" height="{top(CELLS_PER_COLUMN[c]) - 46}" {fill("bridge")}/>'
        for c in PIER_COLUMNS
    ]
    edges = [18, *[e for c in PIER_COLUMNS for e in (x(c), x(c) + 6)], 108]
    for b, x2 in zip(edges[::2], edges[1::2], strict=True):
        r = (x2 - b) / 2
        sp = 49 + r
        p.append(
            f'<path d="M{b} 45H{x2}V{sp:g}A{r:g} {r:g} 0 0 0 {b} {sp:g}Z" {fill("bridge")}/>'
        )
    p.append(
        f'<path d="M10 28H116" {fill("net-line")} stroke-width="3.5" stroke-linecap="round"/>'
    )
    p += [f'<circle cx="{cx}" cy="28" r="4" {fill("net")}/>' for cx in (10, 116)]
    return "\n  ".join(p)


def paint(colors: Palette) -> Fill:
    def fill(role: str) -> str:
        if role == "net-line":
            return f'fill="none" stroke="{colors["net"]}"'
        return f'fill="{colors[role]}"'

    return fill


def by_class(role: str) -> str:
    return 'class="net-line"' if role == "net-line" else f'class="{role}"'


def svg(w: int, h: int, body: str, extra: str = "") -> str:
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" '
        f'role="img" aria-label="Eisenjoch">{extra}\n  {body}\n</svg>\n'
    )


def lockup(c: Palette) -> str:
    text = (
        f'<text x="150" y="84" font-family="ui-monospace, \'JetBrains Mono\', \'SF Mono\', Menlo, Consolas, monospace" '
        f'font-size="60" font-weight="600" letter-spacing="-1" fill="{c["bridge"]}">eisen'
        f'<tspan fill="{c["net"]}">joch</tspan></text>'
    )
    return svg(500, 128, mark(paint(c)) + "\n  " + text)


def css(c: Palette) -> str:
    return (
        f".bridge{{fill:{c['bridge']}}}.fabric{{fill:{c['fabric']}}}.net{{fill:{c['net']}}}"
        f".net-line{{fill:none;stroke:{c['net']}}}"
    )


def favicon() -> str:
    """Follows the colour scheme of the browser."""
    dark = f"@media (prefers-color-scheme: dark){{{css(DARK)}}}"
    style = f"\n  <style>{css(LIGHT)}{dark}</style>"
    return svg(128, 128, mark(by_class), style)


if __name__ == "__main__":
    for name, palette in (("light", LIGHT), ("dark", DARK)):
        (OUT_DIR / f"mark-{name}.svg").write_text(svg(128, 128, mark(paint(palette))))
        (OUT_DIR / f"logo-{name}.svg").write_text(lockup(palette))
    (OUT_DIR / "favicon.svg").write_text(favicon())
