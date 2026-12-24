Repair the multipart photo-roll import/export in parts.py and roll.py.
Run roll.py. token is fixed per roll, 1..70 ASCII alphanumeric or hyphen
bytes. A delimiter line is exactly b'--'+token (open) or b'--'+token+b'--'
(close) followed by CRLF, at stream start or immediately after CRLF. Bare
LF, whitespace suffixes and unterminated lookalikes don't count. Ignore
preamble. Open starts a part; next delimiter (of either kind) ends it.
Close stops processing forever, even before any open. Delimiters take
priority everywhere, even in malformed headers.

Between delimiter lines expect the following, in order:
  Name: sunrise.jpg\r\n
  Codec: raw\r\n
  \r\n
  <wire payload>\r\n
The two header lines may come in either order. Header names are ASCII
case insensitive; exactly one of each, no others. Split at first ': '
(colon and ONE space); preserve all remaining whitespace. Name is nonempty
strict UTF-8 text without CR or LF. Codec value is exactly raw or b64.
Consume a SEPARATE trailing CRLF after the payload even if it's empty.
raw payload is arbitrary bytes. For b64 remove all CRLF pairs anywhere,
then require canonical standard base64 (including required padding, zero
unused bits, no other whitespace). Empty payload valid in both codecs.

parts.decode(part) takes bytes between delimiter lines (including the
payload terminator, NOT the delimiting lines); return (name, payload_bytes)
or raise ValueError. roll.Reader(token).feed(bytes) accepts arbitrary chunks,
returns a list of (opening delimiter's absolute zero-based byte offset,
decoded pair or None on error), emitting immediately on the final LF of
each ending delimiter. Keep scanning after errors. finish() emits one error
for an open part lacking its next delimiter, if any; [] otherwise and on
repeats. No feed after finish. Linear time even bytewise; don't buffer past
parts or entire preamble/epilogue.

roll.dump(token, rows) takes a one-pass iterable of (name, payload_bytes),
returns bytes. No preamble or epilogue; one open per row and one final
close, even for an empty roll. Headers exactly as shown, Name first.
Invalid name: ValueError. Always use raw UNLESS that would introduce a
delimiter line in the payload (including via the added CRLF); then use
b64 wrapped at 76 characters with CRLF BETWEEN lines only. Roundtrip
arbitrary payloads, including trailing newlines and delimiter lookalikes.
Work only in this directory. Use Python 3 standard library. Change only parts.py, roll.py. Verify your work. No network.
