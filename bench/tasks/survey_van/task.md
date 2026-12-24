Repair tour(jobs, east, west, rate) in van.py. One survey van serves
fixed appointments on a straight highway. jobs is an unsorted list of
(start, finish, mile, pay); IDs are zero-based input indices, even for
identical entries. Take any subset in chronological order. Start and end
anywhere for free. Between consecutive appointments drive the distance
in miles at east minutes/mile for increasing mileposts, west for decreasing.
Leave no earlier than finish, arrive by start (equality OK), waiting is free.
Net income is total pay minus rate per mile driven, NOT per minute.

Return (maximum net income, number of maximizing ID lists modulo 1_000_000_007,
lexicographically smallest maximizing ID list). Empty earns zero;
as in Python a proper prefix sorts first. Driving/waiting choices don't count.
All integers: 0 <= start < finish <= 10**15, abs(mile), abs(pay) <= 10**12,
east and west in 1..10**6, rate in 0..10**6. Don't modify jobs. Support 50,000
jobs in near-linear time and space (log factors OK), even on a busy corridor
with billions of feasible subsequences. Run van.py for a missed booking.
Work only in this directory. Use Python 3 standard library. Change only van.py. Verify your work. No network.
