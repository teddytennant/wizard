Fix Jig(limits) for configuring linked machine slides. Slide i (zero-based)
can take any integer position 0..limits[i] inclusive. fit(card) imposes one
or more simultaneous gear constraints in addition to all previous cards.
Card syntax: rows 'i:p,j:q=c' separated by semicolons, no whitespace. All
numbers canonical ASCII decimal integers (no redundant zeroes, -0 or plus).
Each row means p*position[i]+q*position[j]=c. Both coefficients must be
nonzero; i=j allowed. Require a joint integer solution. undo() removes the
last accepted card even if redundant. span(i) returns (minimum, spacing,
count) of DISTINCT feasible positions on that slide over all solutions
(an arithmetic progression; use spacing 0 for a singleton).

Raise ValueError on bad syntax, invalid slide IDs, zero coefficients,
infeasibility or undo underflow. No partial changes or history on error.
Handle 30k slides, 150k calls/rows, absolute input values up to 10**18.
Need polylog work per row/query even alternating fit and undo on a big
assembly; don't enumerate positions or accumulate enormous rational numbers.
Work only in this directory. Use Python 3 standard library. Change only jig.py. Verify your work. No network.
