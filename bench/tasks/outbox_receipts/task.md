Repair the offline uploader in changes.py and outbox.py. Run outbox.py.
Outbox() is empty. push(key, patch, reset=False) snapshots a dict field->string
(None deletes), assigning and returning a global sequence number starting at 1.
Keys and fields are strings. A reset clears the record before applying patch.

send(limit, prepare, finish) selects at entry the first limit distinct keys by
oldest uncommitted push (positive limit). For each without a ticket, freeze all
its pushes into (first_seq,key,reset,patch). Compose in sequence order: last
change per field wins, discard everything before the last reset, and if any
reset, set reset=True and omit final deletes. Include even empty results.

Call prepare(tuple_of_rows) in selection order, skipping ticketed keys. Consume
its one-pass replies (first_seq,ticket) in any order, possibly a subset. Each
reply pins that exact frozen group to a unique string ticket. Then call
finish(tuple_of_tickets) for ALL selected keys now ticketed in original key
order, including earlier retries. Replies (ticket,accepted) in any order:
True commits just that frozen group; False releases it for fresh preparation;
omission keeps it pinned. Skip calls with empty input. Return None.

Either callback (including during iteration) may push more, even on selected
keys, but these pushes never join this send. On the NEXT send, unpinned work
(including omitted prepares and released groups) coalesces with newer pushes;
pinned work blocks newer pushes on that key only, retaining its queue place.
Apply each reply immediately. Unknown or repeated reply id for that call:
raise ValueError immediately without consuming more. On any error stop, keep
all valid replies so far and all pushes, propagate unchanged; in particular
no finish after prepare error. No nested sends; all other inputs valid.
Work only in this directory. Use Python 3 standard library. Change only changes.py, outbox.py. Verify your work. No network.
