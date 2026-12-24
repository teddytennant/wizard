"""Cell references such as B12 and ranges such as A1:C3."""

import re

CELL = re.compile(r"([A-Z]{1,2})([1-9][0-9]{0,5})\Z")


def parse_cell(name):
    m = CELL.match(name)
    if not m:
        raise ValueError(f"not a cell: {name!r}")
    col = 0
    for ch in m.group(1):
        col = col * 26 + ord(ch) - ord("A") + 1
    return col, int(m.group(2))


def cell_name(col, row):
    letters = ""
    while col:
        col, r = divmod(col - 1, 26)
        letters = chr(ord("A") + r) + letters
    return f"{letters}{row}"


def expand(first, last):
    """The cells of the rectangle with these two corners, row by row."""
    c1, r1 = parse_cell(first)
    c2, r2 = parse_cell(last)
    return [
        cell_name(c, r)
        for r in range(min(r1, r2), max(r1, r2) + 1)
        for c in range(min(c1, c2), max(c1, c2) + 1)
    ]
