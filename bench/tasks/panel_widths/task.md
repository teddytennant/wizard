Repair fit(nodes, total) in panels.py. A dashboard is a tree of panels.
Node IDs are indices into the list nodes. Each entry is a tuple
(parent, low, high, ideal, shrink, grow). The one root has parent -1. The
other parents are valid IDs, not necessarily smaller than their children.
Each leaf gets an integer width. A group (any node with children) lays its
children side by side without gaps, so its width is the sum of theirs.

The root must be exactly total wide. EVERY node, even the root and groups
with just one child, needs low <= width <= high and costs
    shrink * max(0, ideal-width) + grow * max(0, width-ideal).
Return None if impossible, otherwise (minimum sum of costs, widths). widths
is the list of LEAF widths in increasing leaf ID order. Among all cheapest
layouts choose the lexicographically smallest such list, regardless of the
order in which leaves occur in the tree. Don't change nodes.

All numbers are integers. Width bounds, ideal and total are in 0..10**15,
low <= high but ideal can lie outside. Rates are in 0..10**9. Handle
1..50,000 nodes in near-linear time and space (log factors OK), even with
deep nesting. Don't loop over width units. Run panels.py for a regression.
Work only in this directory. Use Python 3 standard library. Change only panels.py. Verify your work. No network.
