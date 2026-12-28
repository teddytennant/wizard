Fix non-destructive editing and metering in studio.py and meter.py.
Track(n) starts with version 0: n silent (zero) samples. All arguments are
integers, all sample ranges [lo, hi) nonempty, zero-based and in bounds.

* gain(v, lo, hi, a, b) creates a version based on v with each selected x
  replaced by a*x+b. Include negative and zero gains. No rounding or clipping.
* punch(v, lo, hi, source) instead replaces those samples with the same range
  from version source. Both edits return consecutive version numbers starting
  at 1 in creation order (even no-ops). Any existing version can be used in
  either role. Never change old versions.
* read(v, lo, hi) returns (sum, sum of squares, peak absolute magnitude, first
  absolute sample index attaining that magnitude). Include silent samples.

Support n up to 10**12 and 30k mixed operations; don't allocate by duration.
Use O(log n) time and at most O(log n) new space per call, ignoring integer
bit costs. Run studio.py for a small failing case.
Work only in this directory. Use Python 3 standard library. Change only meter.py, studio.py. Verify your work. No network.
