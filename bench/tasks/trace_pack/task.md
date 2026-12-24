Repair the recorder codec across bits.py and trace.py. pack(samples)
takes a one-pass iterable of signed 64-bit integers and returns bytes; unpack(blob)
returns the list. The archive must be byte reproducible. Reject EVERY noncanonical
or malformed bytes input with ValueError (including padding, overflow, truncation,
extra bytes and nonoptimal widths). Don't allocate by an untrusted count.

Format: uint32 little-endian sample count then consecutive blocks of 32 samples
(last possibly short). Predict x from the previous two original samples as
2*last-older; missing history is zero, NEVER reset at block boundaries. Wrap
x-prediction to signed 64 bits, then zigzag (0,-1,1,-2,... -> 0,1,2,3,...).
Reconstructed samples wrap too.

For each block write one width byte w (0..64), then the low w bits of each
code packed contiguously least-significant bit first, zero-pad to a byte.
Then, for each low field equal to all ones (every field if w=0), append the
code's remaining high bits as shortest unsigned LEB128, even if zero. Widths
that would lose any other high bits are ineligible. Choose the shortest legal
block, ties smallest w. Handle 100k samples. Run trace.py for smoke tests.
Work only in this directory. Use Python 3 standard library. Change only bits.py, trace.py. Verify your work. No network.
