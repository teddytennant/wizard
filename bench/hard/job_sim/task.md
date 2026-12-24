`jobsim` (run as `python3 -m jobsim < plan.txt`) simulates a CI job queue: workers, jobs with dependencies, priorities and concurrency limits, cancellations and worker retirements. The format is described at the top of `jobsim/parse.py`. Its output is correct, but it cannot cope with real plans.

Make it fast. stdout must stay byte-for-byte what the current program prints for any plan.

Sizes to handle: up to 50,000 jobs and 100,000 dependency edges, up to 1,000 workers, any number of limit groups, at most 6 distinct labels, at most 100 `cancel` and 100 `retire` lines, and times up to 10^10. Dependency chains can be tens of thousands of jobs long; the current program crashes or effectively never finishes on some such plans, and yours must produce what its rules imply. Any plan within these sizes should simulate in a couple of seconds of CPU. The check measures several differently shaped plans separately (limit about 6 seconds of CPU each, scaled to the machine) and compares their output.

Python standard library only. The check takes the `.py` files in `jobsim/`; keep the code there.
