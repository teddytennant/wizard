Repair Trails in trails.py for a resort's changing network of undirected
e-bike trails. Trails(deltas) takes a list of signed battery changes at
stations 0..n-1, initially isolated. Keep a forest. All calls are online.

* join(a,b) adds an edge and returns True, or False without change if
  already connected. split(a,b) removes a direct edge and returns True,
  or False without change if absent. Endpoints may coincide.
* set(i,d) replaces the change at i with d.
* ride(a,b,charge,cap) simulates the unique path from a to b, including
  both endpoints (once if equal), without changing anything. At each station
  add its delta and immediately clamp to cap. If negative, stop and return
  (None, first failing station ID); on success return (final charge, None).
  Return None for disconnected endpoints.

Valid indices, all integers, abs(delta) <= 10**12, 0 <= charge <= cap <= 10**15.
Don't mutate deltas. Support n in 1..50,000 and 100,000 mixed calls in linear
space and amortized polylog time per call, including long paths and frequent
rewiring. Run trails.py for a field regression.
Work only in this directory. Use Python 3 standard library. Change only trails.py. Verify your work. No network.
