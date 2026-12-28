Repair the on-call calendar across wall.py, shifts.py and staffing.py.
Keep the Rule constructor/fields and the three public functions. Use stdlib
zoneinfo with installed IANA data. All inputs valid; no mutation. All intervals
half-open. UTC datetimes in and out have tzinfo=datetime.timezone.utc.

1. instants(zone, local) takes an IANA key string and a naive wall datetime.
Return a sorted tuple of distinct UTC datetimes. A repeated wall time yields
BOTH instants (ignore input fold). For a nonexistent time move it FORWARD by
the size of the offset jump, preserving its position within the gap; don't
clamp to the transition. Jumps needn't be an hour or even less than a day.

2. shifts(rule, lo, hi) returns a sorted list of (start, end, nominal_date) for
all occurrences overlapping UTC window [lo,hi). Return full, not clipped,
intervals. Nominal dates start on or after rule.first (a date). Take selected
weekdays (distinct tuple entries, Monday=0) in chronological order in the week
containing first and every rule.every weeks thereafter (weeks start Monday).
Count only selected dates >= first. rule.count limits the number of nominal
dates (None = unbounded), BEFORE overrides and time zone resolution.

Use the naive rule.at time on each nominal date. rule.moves maps nominal dates
to None (cancel) or replacement naive local datetimes in the same zone. Ignore
keys that aren't nominal dates. Apply once, not recursively, even for moves
across years or into/out of the query. Resolve the resulting start via instants;
add rule.minutes of elapsed time in UTC to each start. Keep collisions, even
identical intervals. The returned date always identifies the original slot.

3. coverage(rules, blackouts, lo, hi, minimum) takes one-pass iterables of Rule
and (owner, UTC_start, UTC_end) respectively. Within the window an owner (a str)
is available when at least one of their shifts is active and NONE of their
blackouts is active. Return a chronological list of (UTC_start, UTC_end, tuple
of sorted distinct available owners), clipped to the window. Emit maximal
positive-length intervals of CONSTANT available set with at least minimum
owners; merge adjacent identical sets even across simultaneous handoffs.

Dates are in 1800..2400; every and minimum positive integers, minutes an
integer in 1..10080, count a nonnegative integer or None. Weekdays are nonempty;
lo <= hi; blackout start < end. Handle seconds/microseconds,
empty windows and overlapping blackouts. Seek by calendar arithmetic: a narrow
query over 2,000 old rules must not scan intervening dates or occurrences.
Sweep changes rather than sampling time or rescanning shifts for each boundary.
Work only in this directory. Use Python 3 standard library. Change only wall.py, shifts.py, staffing.py. Verify your work. No network.
