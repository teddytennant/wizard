Repair Scan(read).pump(send) across rows.py and scan.py for resumable
imports. Pull arbitrary nonempty bytes chunks via read(), b'' permanent EOF.
Drain through EOF returning None. Call send(end, fields) per record: absolute
byte offset (from 0) just past it including terminator, and tuple of strings.
Before pulling again deliver every complete record. On either callback error
propagate unchanged; no progress by that callback. Next pump (possibly new
send) resumes exactly, retrying any failed delivery first. Don't redeliver
successes or read again after EOF. Callbacks non-reentrant. Run scan.py.

Strict UTF-8, comma separated, LF or CRLF terminators; EOF also ends a started
record. Blank line = one empty field. A field starting with double quote ends
at a closing quote; inside, preserve even CR/LF verbatim and decode doubled
quotes as one. No quotes in unquoted fields, no junk after closing quotes,
no bare CR outside quotes. On malformed input raise ValueError with sole arg
the bad record's starting byte offset, also on every later pump without I/O.
No delivery from that record onward. Inputs finite. Linear total parsing time
and space bounded by largest record plus largest chunk, even bytewise.
Work only in this directory. Use Python 3 standard library. Change only rows.py, scan.py. Verify your work. No network.
