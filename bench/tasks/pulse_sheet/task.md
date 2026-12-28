Repair lazy incremental recalculation in sheet.py and formulas.py. Keep
Sheet(done), put(name, expr), get(name) -> int. Names are strings. Unset cells
are constant 0. Expressions are integers, ('add', a, b) reading names left to
right, or ('if', test, yes, no) reading test then ONLY yes if nonzero else no.

Cache each successful evaluation with its ordered direct reads and their values.
put only changes the definition and erases that cell's entry (even for identical
writes). On demand validate a cached entry by getting its recorded dependencies
in order. STOP at the first changed value, erase the entry and evaluate afresh.
Otherwise reuse silently. Call the passive done(name, value) exactly once after
each fresh success, even for missing cells or unchanged results. Never on put.

Reentering an active get (including validation) raises ValueError with sole arg
the tuple of names from the first occurrence through the repeat. Abort the get;
retain all erasures and completed entries, no other cache changes. Allow repairs.

Support 40k-deep chains and shared graphs without changing recursion limits.
Skip validation of known-clean subgraphs: repeated reads must stay fast even
with writes outside the current dependency graph. Run sheet.py for a repro.
Work only in this directory. Use Python 3 standard library. Change only formulas.py, sheet.py. Verify your work. No network.
