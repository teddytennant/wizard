Repair allocate(total, weights, caps) in solution.py (stdlib only). Given an
integer total and two integer lists, return a new list of integers summing to total
in input order. Compute proportional shares by weight. Fix every share >= its cap
at that cap, remove those entries and recompute with the remaining units and
weights; repeat until no cap binds. Then floor the remaining shares and award
leftover units one each by descending fractional part, earlier index winning ties.
Use exact arithmetic. Don't mutate inputs. Raise ValueError for unequal lengths,
nonpositive weights, negative caps or total outside 0..sum(caps).
Work only in this directory. Use Python 3 standard library. Change only solution.py. Verify your work. No network.
