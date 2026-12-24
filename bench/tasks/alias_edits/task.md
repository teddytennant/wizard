Repair Directory(notify) in directory.py and aliases.py. Initially empty;
names(uid) returns its tuple of aliases (default ()); owner(alias) the uid or
None. Strings throughout, case sensitive, tuple order matters. Run directory.py.

Within `with d.edit():` use d.replace(rows). Consume a finite one-pass iterable
of (uid, tuple) fully against the unchanged directory, then simultaneously
replace those users' tuples (empty deletes). Swaps allowed. Reject repeated
uids or any alias repeated in the resulting directory with ValueError. Producer
errors take precedence; propagate unchanged. Each replace atomic even if caught.

Changes visible immediately. Nest edits as savepoints: exceptional exit (any
BaseException) restores both indexes and pending notifications to entry state,
propagating unchanged. Successful inner edits merge into parent. Only on outer
success, commit then call notify(uid, before, after) once per net changed uid,
in first touch order (first row in successful replaces, including no-ops,
excluding rolled-back scopes). If callbacks raise Exceptions, still attempt
all then propagate the first unchanged WITHOUT undo. Producers and callbacks
can query but not write. Support 50k users and 50k small edits: constant-time
lookups, edit work proportional to touched data, not directory size.
Work only in this directory. Use Python 3 standard library. Change only aliases.py, directory.py. Verify your work. No network.
