`arena-replay` (`main.c`, `arena.c`, `report.c`) replays an allocation trace against a simulated memory arena. It is correct, and far too slow on real traces.

Make it fast. For every input, stdout must stay byte-for-byte what the current program prints: the same addresses under every placement policy and alignment, the same errors, the same statistics.

Sizes to handle: up to 200,000 trace lines, any capacity up to 2^40, any mix of the commands. That includes tens of thousands of live allocations, tens of thousands of free holes (whether or not a request can actually be placed in them at the alignment it asks for), and many tags. Any such trace should replay in a few seconds of CPU at the very most, ideally well under one. The check measures several differently shaped traces separately (limit about 10 seconds of CPU each, scaled to the machine) and compares their output.

C with the standard library only. The check compiles every `.c` file in this directory together with `gcc -O2 -std=gnu11`.
