Repair the two-file recorder in stripes.py and capture.py. Run capture.py.
Capture(data, index) starts empty. add(channel, payload) queues a byte string
(snapshot even bytearrays), returning its zero-based record number. Channel
is an int 0..255. committed() counts records through the last successful
index flush. No I/O until drain().

Drain seals queued records as one stripe. In data, group by channel in order
of first appearance in that stripe, retaining arrival order per channel. For
each channel encode each byte as (byte - previous) mod 256, previous initially
0 per channel and carried across records AND stripes. Index in original arrival
order: struct '<BQII' per record (channel, absolute start in data, length,
zlib.crc32 of original payload). Empty records count, including for channel
order, and point at the current position within their group. Fields fit.

For each stripe write all data, flush data (even if empty), write all index,
flush index, then publish count. Files are exclusive initially empty binary
append streams with write, flush and reliable tell() only. Loop on short
writes; zero/None means raise BlockingIOError. A write can append ANY prefix
even on exception; flush can fail too. Stop at first failure and propagate
unchanged. Never rewrite bytes, repeat a successful flush or roll back. Next
drain() must finish the exact frozen stripe FIRST, then any intervening adds
as ONE new stripe. Adds across repeated failures of the old stripe accumulate.
Return None when drained; no I/O if idle. No reentry. Linear work in bytes,
records and I/O calls; don't retain drained stripes.
Work only in this directory. Use Python 3 standard library. Change only stripes.py, capture.py. Verify your work. No network.
