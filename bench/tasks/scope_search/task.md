Repair the oscilloscope's triggered waveform search in scope.py.
Scope(samples) indexes a fixed list of 2..100,000 signed 64-bit integer
samples (do not modify it). find(a, b, lo, hi, k) searches for the shape of
samples[a:b] inside samples[lo:hi]. Indices are integers; use half-open,
zero-based ranges in bounds. The search window can be empty. A trigger
always starts on a change:
b-a >= 2 and samples[a] != samples[a+1].

A hit is an integer start s with lo <= s and s+(b-a) <= hi for which there
are rational constants gain > 0 and offset (either sign or zero) such that
samples[s+j] == gain*samples[a+j]+offset for EVERY 0 <= j < b-a. Constants
may differ by hit. Overlaps and the trigger itself count. Return (number of
hits, absolute start of the kth hit in increasing start order or None if
fewer than k). k is a positive integer up to 10**9.

Use exact matching, no tolerance or probabilistic equality. Support 80,000
online queries with long clips and dense matches. Near-linear indexing time
and space (log factors OK), polylogarithmic time per query independent of
clip length and hit count. Run scope.py for a calibration regression.
Work only in this directory. Use Python 3 standard library. Change only scope.py. Verify your work. No network.
