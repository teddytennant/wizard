Repair Calendar in outages.py and windows.py. Run outages.py. Calendar(n)
tracks maintenance outages on integer slots 0..n-1, initially all clear.
All intervals are half-open with integer endpoints 0 <= lo <= hi <= n.

* set(id, span) replaces the entire outage for integer id with (lo,hi),
  or None to cancel it. Returns None. Empty spans and cancelling missing IDs
  are legal. Different IDs can overlap or have identical spans. A slot is
  clear only if covered by NO active outage.
* inspect(lo, hi) returns (number of clear slots, number of maximal clear
  runs, longest) within [lo,hi). Clip to this range BEFORE counting runs
  or comparing lengths. longest is the (start, stop) of the earliest among
  the longest clear runs, or None if none. Runs are contiguous, nonempty.

Support 1 <= n <= 100k and 100k mixed online calls. Use linear space in n
plus IDs, logarithmic work per call. The grader counts Python instructions
including callees: budget 60,000 per replacement, cancellation or inspection
even across tens of thousands of clear runs and overlapping outages.
Work only in this directory. Use Python 3 standard library. Change only windows.py, outages.py. Verify your work. No network.
