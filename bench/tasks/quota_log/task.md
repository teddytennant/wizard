Repair Log(file) in quota.py and wire.py. view() returns a fresh dict of
nonzero balances (initially empty). post(tx, moves) consumes a one-pass iterable
of (account, delta) in order, returns True on commit. tx is uint32, accounts
bytes length 1..255, deltas signed int64; all supplied in range. Balances must
stay in 0..2**63-1 after EACH move; ValueError otherwise. Empty batches allowed.
Reusing a committed tx with the identical move sequence returns False (don't
revalidate balances); different reuse raises ValueError. No I/O on these paths
or on input errors. Propagate producer exceptions unchanged. No partial effects.

Disk: consecutive frames, all integers little endian. uint32 body length, body,
uint32 zlib.crc32(body, previous stored CRC) (seed 0 initially). Body = uint32 tx
then moves to exhaustion. Move = one byte longest common prefix length with
previous account (start each frame with b''), one byte suffix length, suffix,
int64 delta. Posted bodies fit uint32. On construction replay from offset zero;
truncate at FIRST incomplete or invalid FRAME (including noncanonical encoding,
repeated tx even identical, illegal balance), discarding all later bytes too.

Exclusive seekable binary file like BytesIO, initially positioned anywhere.
Don't close it. Reads and writes may be short; read EOF b''. Leave at end, even
after errors. Append then flush before publishing. Zero write means OSError.
On write/flush exception (even after writing bytes), restore bytes, cursor and
all in-memory state and re-raise the same exception; retries must work. Other
file operations reliable. view() may be called during writes/flush. No rereading
after construction; work proportional to batch not history. Run quota.py.
Work only in this directory. Use Python 3 standard library. Change only wire.py, quota.py. Verify your work. No network.
