Repair decode(chunks, limit=4096) in solution.py (stdlib only). Return a lazy
iterator of bytes payloads. The input is a one-pass iterable of arbitrary bytes
chunks, possibly empty. Frames are concatenated: two-byte unsigned big-endian
payload length, payload (possibly empty), then one byte equal to sum(payload)
modulo 256. Yield each verified frame before reading another chunk or validating
the next frame. Raise ValueError on a bad checksum, on any incomplete frame at
EOF, or as soon as a length exceeds the inclusive limit (don't read the body).
Work only in this directory. Use Python 3 standard library. Change only solution.py. Verify your work. No network.
