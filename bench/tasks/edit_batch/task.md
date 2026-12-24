Repair the editor's position codec (coords.py) and simultaneous refactor/undo
engine (refactor.py). All text is Unicode without surrogates. Preserve it verbatim.

Index(text, encoding) supports offset((line, column)) -> Python str boundary
index and position(index) -> (line, column). Zero-based, exact, no clamping.
Columns count encoded units (bytes for 'utf-8', 16-bit units for 'utf-16', code
points for 'utf-32'; no BOM). CRLF is a single break; lone CR and LF also break;
nothing else does. Each line ends just before its break. Even empty text has line
0; a final break starts an empty line. Raise ValueError for unknown encoding or
invalid integer coordinates, including inside a character or CRLF.

apply(text, edits, marks, encoding='utf-16') -> (new_text, new_marks, undo).
edits and marks are one-pass iterables of (start, end, replacement) and
(position, gravity) tuples respectively. All input positions, including start
and end, are original (line, column) pairs. Reject invalid positions, reversed
ranges, overlapping nonempty half-open ranges, inserts strictly inside such ranges
and gravity other than 'left'/'right' with ValueError. At a shared start, emit all
empty-range inserts in input order BEFORE any nonempty edit, regardless of input
order. Touching ranges are fine. Do not mutate inputs.

Return marks as a list in input order, retaining gravity. First collapse a mark
inside [start,end) to start. At that original boundary map left before ALL edits
starting there and right after ALL of them (including replacement text). Both
come after edits ending there from earlier starts. If the result splits a new
CRLF, snap outward in the gravity direction.

Return canonical undo as a list of edits in new coordinates, sorted by start,
restoring the exact original with apply. Form groups of touching input edits
(including inserts and no-ops). Each group's undo replaces its entire emitted
span by its original slice. If an emitted span endpoint splits CRLF, extend that
end outward by one character in BOTH texts. Merge expanded spans that touch or
overlap into one undo per connected group (use the corresponding whole original
slice, no duplicated characters). No edits -> no undo. For example deleting X
in 'a\rX\nb' needs undo [((0,1),(1,0),'\rX\n')].

Support 150k characters, 30k edits and 30k marks, even on one long line. Build
indexes once per text, use sublinear position queries and avoid quadratic passes.
Work only in this directory. Use Python 3 standard library. Change only coords.py, refactor.py. Verify your work. No network.
