Repair hot reload in topology.py and rack.py. Rack(start, stop) starts
empty. live() returns a fresh name -> handle dict. apply(spec) replaces the
whole deployment; spec maps string names to (revision string, tuple of distinct
dependency names). Snapshot it; caller can edit between calls. Missing dependency
or cycle: ValueError before callbacks. Support 30k deep/wide graphs without
changing recursion limits; near-linear work plus sorting. Run rack.py.

Reuse exactly services with unchanged definition (including dependency order)
and all dependencies reused, transitively. For each spec use full topological
order taking lexicographically smallest ready name at each step. Filter that
order for new/rebuilt services; call start(name, revision, tuple of dependency
handles in declared order) returning a unique opaque object. Keep old deployment
visible throughout staging. On start exception call stop(handle) for successful
starts this attempt in reverse order; leave old intact, propagate original.

On success publish together then stop every displaced old handle (including
removed services) in reverse of OLD spec's full order, filtered. Always finish
cleanup despite failures. Raise first stop error if no start error; never undo
publication or retry stops. Propagate errors unchanged. Callbacks may call live()
but not apply(); failures are Exceptions.
Work only in this directory. Use Python 3 standard library. Change only topology.py, rack.py. Verify your work. No network.
