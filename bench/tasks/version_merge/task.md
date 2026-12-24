Repair Diff(readers, before, after) in merge.py. Merge sorted runs into a
snapshot diff without materializing them. readers is a list of zero-arg pulls,
each yielding rows (key, rev, end, value) by nondecreasing bytes key, then
None for EOF. end=None writes bytes value (None deletes) at key. Otherwise
end is bytes > key and deletes [key,end), value None. Revisions and snapshot
bounds are integers, before <= after. At each snapshot the highest revision
<= bound covering a key wins, breaking ties by LOWER reader index, then LATER
row within that reader (even across different start keys). Absent = None.

No pulls at construction. drain(send) runs to exhaustion, returns None.
Prime one head per reader in list order. Repeatedly take smallest (key,index),
refilling that head immediately (never pull after EOF). After consuming and
refilling ALL rows at a key and before taking another, call send(key, old, new)
iff values differ. On pull or send Exception stop immediately and propagate
unchanged. That operation had no effect: retry it first on next drain (use the
new send), never redo successes or lose partial groups. No reentrancy. Further
drains after exhaustion do nothing. Support 100k rows including overlapping
ranges in near-linear time (log factors OK), space O(readers + ranges), not
all points. Run merge.py.
Work only in this directory. Use Python 3 standard library. Change only merge.py. Verify your work. No network.
