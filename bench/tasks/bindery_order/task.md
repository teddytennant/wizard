Repair spool(jobs) in bindery.py. A single press must print every job,
without preemption or idle time, starting at time 0. Job IDs are zero-based
indices into jobs, a list of (parent, duration, rate). A job with parent -1
is ready immediately; otherwise it becomes ready on completion of the named
parent job. Dependencies form an arbitrary forest, not necessarily listed in
parent-first order. Multiple children can print in any order after the parent,
including interleaving their descendants with work from other branches.

Return (minimum charge, list of job IDs in print order). Charge is the sum
of rate * completion time over all jobs. Among all optimal lists take the
lexicographically smallest by ID. Empty costs zero. Integer durations 1..10**12
and rates 0..10**12. Use exact arithmetic. Don't modify jobs. Handle up to
60,000 jobs in near-linear time and space (log factors OK), even with deep
branching chains or large ties. Run bindery.py for a stalled rush job.
Work only in this directory. Use Python 3 standard library. Change only bindery.py. Verify your work. No network.
