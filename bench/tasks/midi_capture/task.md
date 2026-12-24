Repair the live MIDI capture codec across messages.py and capture.py.
Use this exact byte dialect (numbers here are hex). Run capture.py.

capture.Reader(limit).feed(bytes) accepts arbitrary chunks. Return a list of
(start, message) events in COMPLETION order, immediately as determined. start
is the absolute zero-based input byte offset of the first byte actually used
for that message. message is complete bytes including status, or None for an
error. Data bytes are 00..7F; everything else is a status.

* F8..FF are each a one-byte real-time message even inside another message.
  Emit separately; they affect absolutely no state, not even running status.
* 80..EF take two data bytes except C0..DF take one. After completion, more
  data groups reuse the exact last channel status (include it in the output
  but start at the first data byte). All F0..F7 cancel running status.
* F1 and F3 take one data byte, F2 takes two, F6 none. F4, F5 and stray F7
  are each errors. Each orphan data byte is a separate error.
* F0 opens an exclusive message: zero or more data bytes then F7. Include
  both delimiters. limit >= 0 counts only its data bytes. On the first
  excess byte emit one error at the F0 offset; discard further data until a
  non-real-time status, swallowing F7 or processing any other such status
  normally. No further error for that overflow, even at EOF.
* If a non-real-time status interrupts any incomplete message (other than
  the F7 closing an exclusive), emit one error at that message's start, THEN
  handle the new status from scratch. finish() reports any incomplete message
  the same way, returning a list; [] on repeats. No feed after finish.
  Linear time even bytewise, O(limit+1) retained state.

messages.Writer().send(message) takes one complete explicit message as
bytes (no interleaving, no length cap on exclusives). Return bytes for
append to the stream. Omit a channel status iff running status allows it.
Otherwise preserve every byte. Reject malformed messages with ValueError
without changing state. Reader and Writer instances start with no status.
Work only in this directory. Use Python 3 standard library. Change only messages.py, capture.py. Verify your work. No network.
