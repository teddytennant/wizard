Repair audit(costs, fees, probes) in shifts.py. Choose day (0) or
night (1) for each production line 0..n-1. Pay costs[i][choice] per line.
Each (i,a,j,b,w) in fees adds w if i chooses a AND j chooses b. Pairs of
distinct lines may repeat; fees stack. The plant has a consistent wiring:
there exist bits f[i] such that (a XOR f[i]) != (b XOR f[j]) for EVERY
fee. These bits are unknown. Choices need not avoid fees.

Return (minimum total cost, lexicographically smallest minimum-cost bit
string in line order, answers). Each independent probe (i,a,j,b) asks about
ALL globally optimal strings with i set to a and j to b (possibly i==j).
Answer None if none exist (never re-optimize); otherwise the number of lines
whose choice is identical across that subset, including the pinned lines.
Return answers as a list in input order.

Inputs are lists of integer tuples; costs are pairs. All amounts in 0..10**12.
Handle 1..8000 lines, 24000 fees and 80000 probes. Need exact optimization
and batched sensitivity analysis, not enumeration or per-probe graph walks.
Run shifts.py for a pricing regression.
Work only in this directory. Use Python 3 standard library. Change only shifts.py. Verify your work. No network.
