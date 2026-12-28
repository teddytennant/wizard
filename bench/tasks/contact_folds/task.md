Repair the address-book interchange in fields.py and contacts.py. Run
contacts.py. A property is (name, tuple of (key,value) parameters in input
order, tuple of one or more text items). Names and keys match ASCII
[A-Za-z][A-Za-z0-9-]*; return uppercase and forbid duplicate keys ignoring
case. All text is Unicode scalar values. No trimming or normalization.

fields.parse(body) takes unfolded bytes. Strict UTF-8 grammar:
  name followed by zero or more ;key=value then : then comma-separated items.
  Parameter value: either nonempty unquoted text containing none of ; : "
  or double quoted, doubling any embedded double quote. Nothing else escapes
  inside parameters. Neither form may contain CR or LF.
  Items may be empty. Backslash escapes ONLY \\, \, (comma), \n (LF), \r (CR).
  Raw CR/LF forbidden; other characters including quotes and colons literal.
Raise ValueError for malformed bodies.

contacts.render(prop, width) returns bytes. Accept mixed case names and keys,
emit uppercase. Reject invalid properties with ValueError. Use unquoted
parameters whenever legal. Escape only as required. Fold greedily into
physical lines of at most width bytes (integer >=5), not counting each
mandatory CRLF. Every continuation starts with one extra space counting
against width. Never split a UTF-8 character, doubled quote inside a value,
or item escape. Otherwise take the longest fitting prefix, even inside names.

contacts.Reader().feed(bytes) accepts arbitrary chunks and returns a list
of (zero-based raw byte start, property or None on error). LF ends a physical
line; remove one adjacent preceding CR too. If the very next byte is space
or tab, discard that byte and join the next line BEFORE decoding, even in
mid-character or escape. No width restriction on input. Emit each logical
line immediately on seeing the first non-continuation byte after its LF
(that byte starts the next line). Even blank or malformed lines follow this
rule and yield one error each; initial whitespace has no special treatment.
finish() emits the last started logical line even without a terminator, then
returns [] on repeats. No feed after finish. Linear time even bytewise;
retain only the current logical line between calls.
Work only in this directory. Use Python 3 standard library. Change only fields.py, contacts.py. Verify your work. No network.
