Repair Search in snippets.py and postings.py. Run snippets.py. Search()
starts empty. put(doc, words) replaces an integer document ID with a snapshot
of a one-pass iterable of string tokens. If iteration fails, propagate the
same exception and leave the index intact. drop(doc) deletes if present.
Both return None. No reentry.

find(pattern, slack) returns a list of (doc, start, stop), one best snippet
per matching document. Pattern is a tuple of strings (exact match) and None
(match any ONE token), with at least one string. Match as a subsequence at
strictly increasing token positions; skipped tokens anywhere BETWEEN the
first and last selected positions must total <= slack (nonnegative int).
Use 0-based half-open bounds from first selected through last selected.
Choose the shortest snippet, breaking ties by earliest start. Sort results
by (length, doc). Repetitions, empty strings and edge wildcards are legal.

Index positions incrementally for up to 100k documents and 1M tokens. Update
work local to the old/new document. Use the rarest literal by total live
occurrences to bound search work, even inside a single long document. Grader
allows 16,000 Python instructions including callees per short update (both
versions <= 12 tokens) or selective query (pattern <= 8 slots and some
literal occurs <= 6 times across the corpus), regardless of slack.
Work only in this directory. Use Python 3 standard library. Change only postings.py, snippets.py. Verify your work. No network.
