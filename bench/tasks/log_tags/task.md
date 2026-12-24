Fix Reader in tags.py. feed(bytes) takes arbitrary chunks, returns a list
of all newly complete records in order. finish() emits a started final record
(even after a splice), then returns [] on repeats. No feed after finish. A raw
LF (strip one immediately preceding CR too) ends a record unless preceded,
before that terminator, by an odd run of backslashes: then splice away the
last backslash and terminator before ANY decoding. Other CR is data. Never
lose the next record on error. All positions absolute byte offsets from zero.

start is the raw record start, before splices. Emit (start, dict) on success
or (start, error_position) on failure. Preserve whitespace and values. Process
each record in stages; report first error within the first failing stage:
1. Strict UTF-8 (UnicodeDecodeError.start mapped back to raw bytes).
2. Interpret escapes left to right: \\, \;, \=, \n (newline), \u followed by
exactly four ASCII hex digits for one UTF-16 unit. Surrogates valid ONLY as
adjacent escaped high+low, combine them. Bad escape points at backslash (high
if missing valid low). Escaped characters are never syntax; don't unescape twice.
3. Split on unescaped ; then check fields left to right (blank record invalid).
Each needs exactly one unescaped =, nonempty key and no duplicate key. On any
field error point at field start (just after preceding ; or record start, even
before splices). Store keys as NFC(key.casefold()), compare in this form. Values
may be empty. Linear scanning even bytewise; retain only current record between
calls. Run tags.py.
Work only in this directory. Use Python 3 standard library. Change only tags.py. Verify your work. No network.
