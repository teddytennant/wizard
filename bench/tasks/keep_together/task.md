Repair paginate(rows, notes, limit, requests) in folios.py. A report
is a list of (height, note_id, fee) rows. Divide all rows in order into
nonempty pages. Page height is the sum of its row heights PLUS notes[id]
once for each distinct note_id on the page. Repeat a note on every page
that cites it. Height may not exceed limit. Pay only the fee of the last
row on each page, including the final page.

Each independent request (a,b) requires rows[a:b] to lie on one page. Other
rows may share it. Find the cheapest pagination of the WHOLE report under
that request alone. Return a list in request order. Each answer is None if
impossible, else (minimum total fee, number of cheapest cut lists modulo
1_000_000_007, i, j). Of all pages rows[i:j] holding the requested slice in
cheapest layouts, report the smallest i, then the largest j for that i.
Count all cheapest layouts before choosing i and j.

Inputs are lists and an integer limit. All numbers are integers. Row heights
1..10**12, note heights and fees 0..10**12, limit 1..10**15. Valid zero-based
note indices; 0 <= a < b <= len(rows). Don't modify inputs. Support 1..50,000
rows, 1..50,000 notes and up to 80,000 requests in near-linear total time and
space (log factors OK), even when most slices fit. Run folios.py for a tie.
Work only in this directory. Use Python 3 standard library. Change only folios.py. Verify your work. No network.
