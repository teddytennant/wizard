Repair Yard() in coils.py. Each lane A..Z is initially empty. post(s)
executes one or more commands separated by ';', returning a tuple of costs
(integer cents) for just the S commands in order. Exact syntax (one space):
 B a n price   append a coil of n metres to lane a at TOTAL price
 M a b n       remove first n metres of a and append in order to b (may equal a)
 S a n         sell and remove first n metres of a
 R a           reverse lane a end to end, including metres within each coil
Lane arguments are single uppercase ASCII letters. n positive decimal; price
nonnegative decimal with mandatory point and two fractional digits. ASCII,
no signs or leading zeros except a single integer zero. Each coil's original
first k metres cost round-to-nearest-even(k * total cents / original length).
This defines individual metre costs permanently, even after cutting and turning.
front(a,n) quotes the first n metres in cents without changing anything (n a
positive int, a a valid lane). undo()/redo() step backward/forward one post;
a new success including a no-op clears redo. Raise ValueError on unavailable
history, bad syntax or insufficient length at any step. Errors leave all state
including undo and redo unchanged. Support 100k commands/steps, n and total
cents up to 10**18 per command. Need polylog work per command/query, even
turning whole lanes and moving long runs of fragments. No float rounding.
Work only in this directory. Use Python 3 standard library. Change only coils.py. Verify your work. No network.
