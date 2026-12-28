Users of the `sheet` package report that values go stale or wrong after edits, that cells stay `#CYCLE!` after the
cycle is gone, and that editing a large sheet is slow. README.md states what the package promises, including which
formulas may be evaluated after an edit.

Make the package do all of it, not only fix the reported cases. We will check it against the README over many random
histories of edits, with batches, names, undo and cycles. Keep the public API.
