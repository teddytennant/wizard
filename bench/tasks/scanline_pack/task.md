Fix the grayscale strip codec in pixels.py and strip.py. Run strip.py.
Rows are bytes, one byte per pixel, fixed width 1..16384. A body consists
of consecutive packets starting at column 0. For control byte c:
* 0..127: take the following c+1 bytes literally.
* 128..191: repeat the following single byte c-126 times.
* 192..255: copy c-191 pixels from the same columns of the previous good
  row (illegal if none yet). No payload.

pixels.unpack(body, width, above=None) returns row bytes. Accept ANY packet
sequence producing exactly width pixels with no leftovers, else ValueError.
pixels.pack(row, above=None) returns canonical body bytes: minimize total
byte length, then number of packets, then lexicographic order of the entire
body (unsigned bytes, smallest wins). above when supplied is a full row of
the same width. Support full widths with O(width) space, not a string for
every prefix/suffix.

strip.Writer(width).write(row) returns one frame as bytes: 2-byte unsigned
little-endian BODY length, then canonical body. Remember this row as above
for the next write. Wrong row length: ValueError, no change.
strip.Reader(width).feed(bytes) accepts arbitrary chunks and returns a list
of all frames completed by this call, each as row bytes or None for malformed
body. Always consume exactly the advertised frame even on error; never emit
early. A bad frame leaves the predictor unchanged. finish() returns [None]
for a partial final frame (including partial header), otherwise []; repeats
return []. No feed after finish. Both reader and writer start without a
predictor. Decode in linear time even bytewise; between calls keep only
the predictor and any unfinished frame.
Work only in this directory. Use Python 3 standard library. Change only pixels.py, strip.py. Verify your work. No network.
