Repair wrap(words) in margins.py. An editor gives each word its own
line settings in case it starts a line. Split the list into nonempty lines,
in order, without splitting or dropping words. Each entry is a tuple
(width, low, target, high, fee). A line uses the low, target and high of its
FIRST word. Its length is the sum of the widths plus one space between
adjacent words. Require low <= length <= high. Charge (length-target)**2
plus the fee of the LAST word. Negative fees reward good breaks. All rules
apply to the final line too.

Return None if impossible, else (minimum total charge, ends). Among cheapest
layouts use the fewest lines, then the lexicographically smallest list of
exclusive line ends (as in Python slicing, include len(words) for nonempty
input). Empty gives (0, []). Don't change words. All integers: widths in
1..10**9, 0 <= low <= target <= high <= 10**12, abs(fee) <= 10**18.
Support up to 50,000 words in near-linear time and space (log factors OK),
even when most lines fit. Run margins.py for a missed break.
Work only in this directory. Use Python 3 standard library. Change only margins.py. Verify your work. No network.
