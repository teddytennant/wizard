Repair Royalties in royalties.py and buckets.py. Run royalties.py. Maintain
an initially empty inner join of rights R and plays P on track. Each table
has its own integer row IDs. R rows are (track,label,rate), P rows are
(track,market,units); all fields signed integers. Duplicate rows count.

* get(label,market) returns None for no matching pairs, else a tuple:
  (pair count, distinct matched track count, sum of rate*units over pairs).
  Zero totals still count. Include every combination on a shared track.
* edit(changes) applies a one-pass iterable of ('R' or 'P', id, row or None)
  as one batch. Replace by ID; None deletes if present. Last per table/ID
  wins. If iteration raises, propagate unchanged with no effects. No reentry.
  Return a fresh dict {(label,market): (old get, new get)} for exactly the
  groups whose result changed, comparing before and after the entire batch.

Maintain the view incrementally. Work in changed rows and matching buckets
(distinct label or market per track), not all tracks, rows or joined pairs.
Support 50k rows. Grader counts Python instructions including callees: at
most 18,000 per get or small edit (1-4 rows, at most 3 labels and 3 markets
per touched track) on skewed data with thousands of duplicates.
Work only in this directory. Use Python 3 standard library. Change only buckets.py, royalties.py. Verify your work. No network.
