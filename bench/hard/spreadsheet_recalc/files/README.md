# sheet

A spreadsheet engine that keeps formula values up to date as cells are edited.

```python
from sheet import Sheet

s = Sheet()
s.set("A1", "2")
s.set("B1", "=SUM(A1:A3)*10")
s.get("B1")          # 20
```

## Values

`get` returns an int, an `Error`, or `None` for an empty cell. An empty cell counts as 0 in arithmetic and is
skipped by `SUM`, `COUNT`, `MIN` and `MAX`, so it is not the same value as 0. A formula that only refers to an
empty cell has the value 0.

`+ - * /` work on integers (`/` rounds down, dividing by zero is `#DIV/0!`). Comparisons give 1 or 0.

## What a formula reads

- Operators and functions read all their arguments, left to right. A range reads every cell in it.
- `IF(c, a, b)` reads `c`, then only the branch taken. If `c` is an error that is the result and neither branch is read.
- `IFERROR(a, b)` reads `a`, and reads `b` only if `a` is an error. `ISERROR(a)` is 1 or 0.
- When several operands are errors, the leftmost wins.

## Cycles

A cell that can reach itself through the cells it reads is `#CYCLE!`, whatever its formula would do with an
error (`IFERROR` does not rescue a cell that is part of the cycle). A cell outside the cycle that reads one of
its cells sees an ordinary error value. A cycle that exists only in a branch that is not taken is no cycle.
When an edit breaks a cycle, the cells get their ordinary values again.

## Editing

- `set(cell, text)`: a number, a formula starting with `=`, or `""` to clear. Text that cannot be parsed raises
  `ValueError` and changes nothing.
- `define_name(name, target)`: `target` is a cell, a range or `None`. Formulas may use a name before it is
  defined; until then it is `#NAME?`.
- `with s.batch():` applies several edits together. Batches nest. If a block raises, the edits made in that
  block do not happen.
- `undo()` takes back the last edit or outermost batch.
- `register(name, fn)` adds a function. `fn` is called once per evaluation of the call with the list of argument
  values (ranges spread out, errors included, `None` for empty cells).

## Recalculation

Values are current when `set`, `define_name`, `undo` or the outermost batch returns. As long as no cell is in a
cycle, neither before nor after the edit:

- each formula is evaluated at most once per edit or batch;
- a formula is evaluated only if the edit set that cell, or redefined a name it mentions, or changed the value
  of a cell it read the last time it was evaluated.

An edit costs time in proportion to the formulas that depend on what changed (and the ranges they read), not to
the size of the sheet. Chains of 10,000 cells that each read the previous one are ordinary.
