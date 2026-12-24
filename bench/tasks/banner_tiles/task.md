Repair Banner in banner.py. A two-row display has columns numbered
from zero. Banner(columns) takes a list of (blocked, top, bottom, upright)
tuples. In blocked, bit 1 marks the top cell and bit 2 the bottom (mask
0..3). Place any number of two-cell ads. Each must cover two adjacent free
cells in one row or one column. No overlap, no wrapping. Cells may stay
empty. A horizontal ad earns top or bottom from its LEFT column; a vertical
ad earns upright from its column. Earnings add.

Encode a layout as a list of column codes. At each column add 1 if a top
horizontal ad STARTS there, 2 if a bottom one starts there and 4 for a
vertical ad. Nothing starts there gives 0. Compare code lists in normal
Python order, left to right.

* edit(i, column) replaces one tuple. Recompute choices freely after edits.
* read(i) returns (maximum total earnings, number of maximizing layouts
  modulo 1_000_000_007, code at i in the lexicographically smallest such
  list, code at i in the largest). Optimize the whole display. Count zero
  value ads as distinct placements, not the order of placing ads.

Don't modify the input. Valid indices, integer earnings in [-10**12,10**12].
Support 1..16,000 columns and 32,000 mixed calls online. Use linear space,
near-linear setup and O(log n) time per call. Run banner.py for a bad bid.
Work only in this directory. Use Python 3 standard library. Change only banner.py. Verify your work. No network.
