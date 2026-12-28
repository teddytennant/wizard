Repair Dispatch in dispatch.py. A utility's service roads form a fixed
undirected tree. Dispatch(n, roads) takes sites 0..n-1 and a list of (u,v,t)
edges, travel times t in 1..10**9. Initially no crews are available.

* staff(site, count) REPLACES the number available there with count (0..10**9).
* survey(site, budget) returns (number of available crews within budget,
  sum of their one-way travel times to site). Include crews exactly at the
  limit and at site itself. Count each crew separately. No change to staffing.

All inputs are integers, budgets in 0..10**15. Answer online, exactly. Don't
mutate roads. Support 1..40,000 sites, even deep chains or high fan-out, and
80,000 mixed calls. Near-linear preprocessing and space, polylogarithmic time
per call. Run dispatch.py for a failing field report.
Work only in this directory. Use Python 3 standard library. Change only dispatch.py. Verify your work. No network.
