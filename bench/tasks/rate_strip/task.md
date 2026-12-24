Repair strip(lo, hi, offers) in quotes.py. Compile an integer-time
price comparison chart over [lo,hi). Offer IDs are indices into the input
list. Each (vendor, start, stop, base, slope) quotes base + slope*(t-start)
at every integer start <= t < stop. Quotes outside the chart don't matter.
At each tick rank all active offers by increasing (price, ID). Keep the
winner and the first subsequent offer from a DIFFERENT vendor. Use None
for either missing ID. Compare vendor strings exactly.

Return a list of (start, stop, winner ID, alternate ID) tuples in increasing
time order, covering the whole chart including gaps. Use maximal nonempty
half-open runs where the ordered ID pair stays constant, even if prices or
losing offers change. All numbers integers: -10**18 <= lo <= hi <= 10**18,
same bounds and order for start, stop; abs(base) <= 10**36, abs(slope) <=
10**18. Don't modify offers. Handle up to 40,000 offers, even all overlapping,
in near-linear time and space in input plus output (log factors OK), not
per tick or per pair of offers. Run quotes.py for an example.
Work only in this directory. Use Python 3 standard library. Change only quotes.py. Verify your work. No network.
