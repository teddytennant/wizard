Fix plan(base, target) in delta.py for the firmware updater. Both inputs
are bytes. Return a list of instructions emitting target in order from scratch:
('add', data) emits literal bytes for 2+len(data) wire bytes; ('copy', p, n)
emits n bytes starting at zero-based offset p entirely inside the immutable
base for 5 wire bytes. Each instruction must emit 1..65535 bytes. Base ranges
can be reused freely.

Minimize total wire bytes, then instruction count. Break remaining ties at the
first differing instruction: prefer copy to add, then longer output, then
smaller offset. Need the exact canonical plan even for repetitive images up
to 120,000 bytes each. Avoid quadratic time and space (including scanning the
base for each position or enumerating every possible length). Run delta.py
for a repro.
Work only in this directory. Use Python 3 standard library. Change only delta.py. Verify your work. No network.
