Fix build_waves(deps, targets) in solution.py using only the stdlib. deps is
a dict of string job names to lists of prerequisites; targets is an iterable of
names. Return a list of sorted lists: each wave contains ALL remaining jobs whose
prerequisites finished in earlier waves. Include only targets and their transitive
prerequisites, each once; ignore duplicate edges. Don't mutate deps. Raise
KeyError(missing_name) for a reachable unknown job, otherwise ValueError for a
reachable cycle. Ignore unrelated errors. Support chains of 3,000 jobs.
Work only in this directory. Use Python 3 standard library. Change only solution.py. Verify your work. No network.
