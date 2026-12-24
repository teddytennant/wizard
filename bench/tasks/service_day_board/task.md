Repair the transit board across services.py, feed.py and board.py. Run
board.py. Preserve Trip and Board(trips, exceptions). Inputs valid, modest
calendars, naive local datetimes. Snapshot both one-pass iterables. Each Trip
has a unique string code and runs on weekdays in days (Monday=0) between
first and last dates inclusive. Exceptions (code,date,active_bool) override
that schedule, even outside the range; last for a service date wins.

Stops in route order are (name,minute,min_travel) tuples. Names can repeat.
Scheduled minutes from service midnight are nondecreasing, possibly >=1440.
min_travel is nonnegative minutes from preceding stop (0 at first), at most
the scheduled gap. Delays may shift calls even to previous calendar dates.

update(messages) consumes a one-pass stream of (code,date,index,revision,patch)
for the original service date. At index None patch may contain cancel (bool);
at zero-based stop indices skip (bool) and/or delay (signed integer minutes).
For EACH FIELD independently, highest integer revision wins across updates,
last in stream order breaks ties. Omitted fields unchanged. Explicit None
restores default (False or, for delay, no checkpoint) but retains revision.
Snapshot each patch before advancing. Publish whole update only on exhaustion;
propagate producer exceptions unchanged. Producer may query, not update.

calls(code,date) returns () if inactive or cancelled; otherwise a tuple with
one datetime per stop, None at skipped stops. Start with delay 0. At each stop
a checkpoint REPLACES the running delay. Actual time is scheduled plus running
delay, raised if needed to previous actual + min_travel. This floor doesn't
change the running delay. Compute through skipped stops too, including their
checkpoints and floors. Skipping only hides a call.

rides(src,dst,lo,hi) returns sorted list of (departure,arrival,code,service_date,
boarding_index,exit_index) for every served src call departing in [lo,hi) with
a later served dst on that run. Use FIRST such later index, even for src==dst;
arrival need not lie in window. No transfers. Sort by full tuple.
Work only in this directory. Use Python 3 standard library. Change only services.py, feed.py, board.py. Verify your work. No network.
