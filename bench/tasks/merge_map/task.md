Fix the review tool's merge(base, left, right) across hunks.py and
review.py. Base and replacements are bytes. Each side is a sorted list of
(lo,hi,replacement) edits to half-open BASE offsets (0 <= lo <= hi <= len).
On one side each end <= next start. Multiple insertions at one offset on
one side count as ONE insertion (concatenate in input order).

Group edits transitively by overlap. Positive-length ranges overlap iff
sharing a byte. Insertions overlap each other at the same offset and overlap
a range only STRICTLY inside; at a boundary they come after ranges ending
there and before ranges starting there. Never discard no-op edits before
grouping. For each group take its smallest covering base span and render
that span independently with each side's edits, retaining untouched gaps.
If renderings agree, use that. If one equals the original span, use the
other. Otherwise use left but flag a conflict.

Return (merged_bytes, conflicts). In document order each conflict is a tuple
of four (start,end) pairs locating the group's span in base, full left file,
full right file and merged file respectively (half-open, exclude adjacent
edits outside the group). Preserve empty spans. Handle 150k edits and 10 MB
files without quadratic work. Run review.py for an example.
Work only in this directory. Use Python 3 standard library. Change only hunks.py, review.py. Verify your work. No network.
