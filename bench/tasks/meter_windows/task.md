Repair utility settlement in dial.py and billing.py. Follow the repo
conventions in AGENTS.md. Run billing.py. Inputs are valid, unsorted, one-pass
iterables. Times are signed integer ticks, possibly billions of ticks apart.

spans(readings, modulus) takes (time, revision, value) rows. Revisions are
integers; value is a dial position in range(modulus) or None for a void.
modulus is a positive multiple of four up to 10**18. Return a chronological
list of (start, end, units) for consecutive usable readings, including zero
usage. Don't extrapolate or bridge a reset.

bill(readings, modulus, changes, lo, hi) reports just [lo,hi), lo <= hi.
Each (time, band) change takes effect at that tick until replaced, last input
wins simultaneous changes. No coverage before the first change. Where both
meter and band have coverage, apportion usage uniformly over time. Return a
dict mapping each covered band (string) to (total ticks, total units), even
if units are zero. Adjacent reports must add up exactly. Handle 100k rows of
each kind in near-linear time after sorting, without expanding ticks.
Work only in this directory. Use Python 3 standard library. Change only dial.py, billing.py. Verify your work. No network.
