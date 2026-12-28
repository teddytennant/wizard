Repair transfer(db, moves) in solution.py using sqlite3 and stdlib only. db is
an open SQLite connection with stock(sku TEXT PRIMARY KEY, units INTEGER NOT NULL).
Apply a one-pass iterable of (source_sku, destination_sku, quantity) in order,
subtracting and crediting integer units. Raise ValueError for nonpositive quantity,
identical or unknown SKUs, or insufficient source stock at that step. SKUs are
arbitrary strings. The whole call is atomic: on any error undo its changes and
re-raise, including iterator errors. Preserve any caller transaction and its prior
work on success or failure. If none was active, finish with none active and commit
on success. Leave the connection open.
Work only in this directory. Use Python 3 standard library. Change only solution.py. Verify your work. No network.
