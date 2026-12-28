Repair exchange(db, token, rows) in booking.py and manifest.py. Run
booking.py. db is an open sqlite3 connection with the schema in booking.py
and foreign keys enabled. Don't change schema or connection settings. All
IDs and tokens are arbitrary Unicode strings without surrogates. Read the
finite one-pass iterable of (party, expected_revision, tuple_of_seats)
completely before database work. Propagate producer errors unchanged, even
on replay. Revisions are nonnegative integers; all revisions fit SQLite.
Assume initially valid data, default row and text factories.

Each party appears at most once. Each seat appears at most once in the
whole request. Reject duplicates with ValueError. Row and seat order have
no significance. Persist one receipt per success in the same transaction:
body is JSON of the rows sorted by party with each seat tuple sorted;
answer is JSON of the returned dict. Use json.dumps with sort_keys=True
and separators=(',',':'), default escaping. Same token and body returns
the saved answer as a fresh dict BEFORE checking current state. Same token
and different body: ValueError. Only the database remembers successes.

For a new token, check all expected revisions (unknown party: 0, no seats).
Simultaneously replace the listed parties' entire seat sets. Swaps OK;
unknown seats, stale revisions or any final double booking: ValueError.
For each party whose set changed, increment its revision once; keep even
empty parties after cancellation. Don't create rows for unchanged unknown
parties. Return a dict of every requested party to its resulting revision.
Empty and no-op requests also earn receipts.

Atomic even on SQLite statement errors including trigger failures and
deferred constraint failure at commit. Roll back only this call and re-raise unchanged.
Preserve caller transactions, work and savepoints, leaving success subject
to caller rollback. If no transaction on entry, commit on success and leave
none open either way. No concurrency or automatic transaction rollback;
cleanup reliable. Support default isolation_level and None.
Work only in this directory. Use Python 3 standard library. Change only manifest.py, booking.py. Verify your work. No network.
