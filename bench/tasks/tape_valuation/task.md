Repair Tape in tape.py and marks.py for retroactive trade valuation.
Run tape.py. Tape(n) initially has no fills or marks. Ticks are integers
0..n-1. Operations arrive online, in arbitrary tick order.

* mark(tick, price) sets the single reference price at tick. None removes
  that mark. Every fill uses the latest mark AT OR BEFORE its tick in the
  current data, even if inserted later; no such mark means unpriced.
* fill(id, row) replaces an integer fill ID with (tick, units), or None to
  delete it. Many fills can share a tick. Units and prices are signed ints;
  zero is valid. Both methods return None; deleting absent data is a no-op.
* value(lo, hi) for 0 <= lo <= hi <= n returns (count of priced fills,
  sum of their units, sum of units * applicable price) in [lo,hi). Include
  prices carried in from before lo. Exclude unpriced fills entirely.

Support n up to 100k and 200k calls. Use linear space in n plus fill IDs,
polylogarithmic work per call, including changes repricing most of the tape.
Grader meters mixed calls with a budget of 32,000 Python instructions per
call including callees, even for wide ranges and dense fills and marks.
Work only in this directory. Use Python 3 standard library. Change only marks.py, tape.py. Verify your work. No network.
