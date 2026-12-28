Repair the stencil editor in film.py and press.py. Follow the repo
conventions in AGENTS.md. Run press.py. Coordinates start at top left; x grows
right and y down. In memory, images are nonempty lists of equal-length,
nonempty bytes rows, top down, one byte (0 or 1) per pixel.

film.write(rows) returns compressed bytes. Pack each row to whole bytes, then
packetize separately. A control byte c < 128 introduces c+1 literal bytes;
c > 128 repeats the next byte 257-c times. Control 128 ends each row (even
the last). film.read(width, height, data) reverses this. Accept nonoptimal
packets too. Raise ValueError on malformed bytes: short or long rows, bad
padding, missing payloads or terminators, extra data, etc.

press.expose(width, height, layers) starts with a zero sheet. Consume a
one-pass iterable of (w, h, data, x, y, turns, mode) layers in order. Decode
each film even if clipped away. Place it with turns clockwise quarter turns
(0..3). Clip to the sheet. A source 1 sets, clears or toggles the target for
mode 'ink', 'erase' or 'xor'; a 0 never changes it. Return compressed sheet
bytes. All inputs except film data are valid. Dimensions 1..32768, signed
integer positions. Support a million pixels total, including wide solid rows.
Work only in this directory. Use Python 3 standard library. Change only film.py, press.py. Verify your work. No network.
