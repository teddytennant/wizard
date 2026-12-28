Repair pack(reels) and unpack(packet) in reels.py for a looping display.
reels is a list of nonempty bytes objects. Make one row per (reel index,
start offset), both zero-based. Its key is the INFINITE cyclic reading from
that start, wrapping within that reel. At the first unequal byte sort smaller
first, except sort larger first if an odd number of bytes in the common prefix
have their high bit set. Identical infinite keys tie by increasing (index,
offset), regardless of reel length. No end markers.

Return a tuple (lengths, anchors, runs). lengths and anchors are tuples in
input order: byte lengths and zero-based sorted row numbers for start 0.
Read off the byte immediately BEFORE each sorted row's start (wrap too).
runs is this column as a tuple of maximal (byte value, count) pairs.

unpack returns the original list. Packets supplied have the stated tuple
shapes, positive lengths and counts with equal totals, one in-range anchor
per reel and byte values 0..255 (integers throughout). Raise ValueError if
no list packs to exactly that packet. Support 0..80,000 total bytes, including
repeated and unequal periods. Near-linear time and space (log factors OK),
exact comparisons, no input mutation. Run reels.py for a regression.
Work only in this directory. Use Python 3 standard library. Change only reels.py. Verify your work. No network.
