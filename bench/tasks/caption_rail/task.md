Repair retime(cues) in captions.py. Keep subtitles in input order with
fixed durations. Each tuple (target, early, late, lo, hi, duration, gap) gives
an ideal start, two penalty rates, an inclusive window of allowed START ticks,
a duration and the maximum blank time until the next subtitle. Choose integer
starts x. Each next start must be between x+duration and x+duration+gap
inclusive (ignore final duration and gap). Pay early per tick before target,
late per tick after it, even when target lies outside the window.

Return None if impossible. Otherwise return (minimum total penalty,
lexicographically smallest optimal start list, lexicographically largest
optimal start list). Empty gives (0,[],[]). No input mutation. All integers,
abs(target), abs(lo), abs(hi) <= 10**18, lo <= hi; rates, duration and gap
0..10**12. Handle lists of up to 60,000 cues in near-linear time and space
(log factors OK), independent of tick spans and rate magnitudes. Run captions.py.
Work only in this directory. Use Python 3 standard library. Change only captions.py. Verify your work. No network.
