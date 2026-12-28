# TMX/1: server side

TMX carries many byte streams over one reliable, ordered connection. This document
describes the server. "Peer" is the client.

## 1. Frames

All integers are big-endian.

    +--------+---------+-----------+------------+-----------------+
    | type:1 | flags:1 | stream:4  | length:2   | payload: length |
    +--------+---------+-----------+------------+-----------------+

| type | name     | stream   | payload |
|------|----------|----------|---------|
| 0    | HELLO    | 0        | magic `TMX1` (4 bytes), then zero or more settings entries (section 4) |
| 1    | OPEN     | nonzero  | 0 to 1024 bytes of opaque metadata |
| 2    | DATA     | nonzero  | see 5.1 |
| 3    | CREDIT   | 0 or id  | exactly 4 bytes: increment |
| 4    | RESET    | nonzero  | exactly 4 bytes: error code |
| 5    | PING     | 0        | exactly 8 bytes |
| 6    | PONG     | 0        | exactly 8 bytes |
| 7    | SETTINGS | 0        | zero or more settings entries |
| 8    | ACK      | 0        | empty |
| 9    | BYE      | 0        | exactly 8 bytes: last stream id (4), error code (4) |

Flags: `END` = 0x01 (valid on OPEN and DATA), `PADDED` = 0x02 (valid on DATA).
All other flag bits, and flags on other frame types, are ignored. Frames of a type
not in the table are ignored completely (after HELLO), whatever their stream id
and length.

Error codes: 0 NONE, 1 PROTOCOL, 2 FLOW, 3 STREAM_CLOSED, 4 FRAME_SIZE, 5 REFUSED,
6 CANCEL.

## 2. Starting

The server's first outbound frame is its HELLO, queued when the session is
created. It carries the entries of the server's configuration, in this order,
each only if it differs from the default: INITIAL_WINDOW, MAX_FRAME, MAX_STREAMS.

The first inbound frame must be HELLO with the right magic. Anything else,
including a frame of an unknown type, is a connection error PROTOCOL. A second
HELLO is a connection error PROTOCOL.

The peer's HELLO settings are applied as if they came in a SETTINGS frame, but
are not acknowledged. The server's HELLO settings are in force from the start and
are never acknowledged by the peer.

## 3. Checking a frame

A frame is acted on only once all of it has arrived, with one exception: a frame
whose declared length is greater than the server's MAX_FRAME (the value in force,
see 4.2) is a connection error FRAME_SIZE as soon as its 8 header bytes are in.
This applies to every type, known or not.

A complete frame is then checked in this order; the first failure decides:

1. The HELLO rules of section 2.
2. Unknown type: ignore the frame.
3. Stream id: 0 where the table says 0, nonzero where it says nonzero
   (CREDIT takes either). Otherwise connection error PROTOCOL.
4. Payload length against the table (and for HELLO/SETTINGS, the entries must be
   a whole number of 6-byte entries; OPEN at most 1024). Otherwise connection
   error FRAME_SIZE.
5. The rules for that type.

## 4. Settings

An entry is `id:2, value:4`. Entries are applied one by one in order; an id may
repeat. Unknown ids are ignored.

| id | name           | default | allowed |
|----|----------------|---------|---------|
| 1  | INITIAL_WINDOW | 65535   | 0 to 2^31-1, else connection error FLOW |
| 2  | MAX_FRAME      | 16384   | 64 to 65535, else connection error PROTOCOL |
| 3  | MAX_STREAMS    | 100     | any |

### 4.1 The peer's settings

They limit what the server sends. When INITIAL_WINDOW changes, the difference
(new minus old) is added to the send window of every stream that is not closed.
A send window may become negative this way; that stream then sends no data until
credit brings it above zero. If an addition takes any send window above 2^31-1,
that is a connection error FLOW. The connection window is never changed by
INITIAL_WINDOW. MAX_FRAME limits the payload length of DATA the server sends.
MAX_STREAMS from the peer has no effect on a server.

On receiving SETTINGS, the server applies all entries and then queues one ACK.
If an entry is invalid, the earlier entries stay applied and no ACK is queued.

### 4.2 The server's own settings

The application may change them after the start (`UpdateSettings`). The server
queues a SETTINGS frame with exactly the entries given, and keeps using the old
values until the matching ACK arrives, because the peer may not have seen the new
ones yet. SETTINGS frames are acknowledged in the order sent; each ACK puts the
oldest unacknowledged one in force. An ACK with none outstanding is a connection
error PROTOCOL. When a new INITIAL_WINDOW comes into force, the difference is
added to the receive window of every stream that is not closed (it may become
negative). MAX_FRAME in force limits inbound frames; MAX_STREAMS in force limits
OPEN.

`UpdateSettings` with a value outside the table's allowed range returns an error
and does nothing. Unknown ids are not an error there; they are sent as given.

## 5. Streams

The peer opens streams with OPEN. Ids must be odd and greater than every id used
in an earlier OPEN; otherwise connection error PROTOCOL. Ids that are skipped
are closed (see 5.4, "closed normally").

A stream has two directions. The peer's direction ends with the END flag on OPEN
or DATA. The server's direction ends when a DATA frame with END is *written*
(returned by `Pull`). A stream with both directions ended is closed normally.

If accepting an OPEN would make the number of streams that are not closed exceed
MAX_STREAMS in force, the server queues RESET(REFUSED) for it. The id is used up,
no event is raised, and the stream is closed "by server reset".

### 5.1 DATA and receive windows

If `PADDED` is set, the first payload byte is the pad length P, followed by the
data and then P bytes of padding. The payload must be at least 1 + P bytes, else
connection error PROTOCOL. The whole payload (pad length byte, data and padding)
counts against flow control.

The server keeps one receive window for the connection (starts at 65535) and one
per stream (starts at INITIAL_WINDOW in force when the OPEN is processed). A DATA
payload of length n is handled in this order:

1. The stream state rules (5.4).
2. Padding well-formed.
3. n greater than the connection receive window: connection error FLOW.
   Otherwise subtract n from the connection window.
4. If the stream is closed by server reset: return n to the connection (5.2),
   and stop.
5. If the peer's direction has already ended: stream error STREAM_CLOSED.
   Return n to the connection, and stop.
6. n greater than the stream receive window: stream error FLOW. Return n to the
   connection, and stop. Otherwise subtract n.
7. Raise a data event if the data (without padding) is not empty. Then, if END
   is set, the peer's direction ends; raise an end event.
8. The padding overhead (n minus the data length) is returned at once, to the
   stream and to the connection (5.2).

A *stream error* means: the server resets the stream (5.3) with that code and
raises a reset event. In steps 5 and 6 the reset, including the return of
unconsumed bytes that it causes, happens first; returning n is a separate return
made after it.

### 5.2 Returning credit

Bytes are *returned* when the application calls `Consume`, or automatically in
the cases above. The connection and each stream each keep a count of returned
bytes not yet announced.

Returning 0 bytes does nothing. Returning k bytes to a level adds k to its
count. Then, if the count is at least
the threshold, the server queues CREDIT with the count as increment, adds it to
that receive window, and sets the count to 0. The threshold is half (rounded down,
but at least 1) of 65535 for the connection, and of INITIAL_WINDOW in force at
this moment for a stream. Nothing is returned to a stream (no count, no CREDIT)
once the peer's direction has ended or the stream is closed.

When one action returns bytes to both levels, the stream is done first.

`Consume(id, k)`: the application has used k bytes of data delivered on stream
id. The server tracks, per stream, delivered data bytes not yet consumed. k
larger than that, or an id that never raised an open event, returns an error and
does nothing. This works after the stream is closed or reset too (the connection
still gets its bytes back). k = 0 does nothing.

### 5.3 Reset

Resetting a stream (because of a stream error, or the application calling
`Reset(id, code)`) queues RESET with the code, discards all data and any END the
application queued for it, and closes it "by server reset". In addition, all
delivered but unconsumed data bytes of the stream are returned to the connection
at once, and are no longer consumable.

`Reset` on a stream that is closed or was never opened returns an error and does
nothing.

A RESET from the peer discards queued data and END, closes the stream "by peer
reset", raises a reset event with the peer's code, and returns the unconsumed
bytes to the connection in the same way. It queues nothing else (apart from a
connection CREDIT that the returned bytes may cause).

### 5.4 Frames on streams that are not open

A stream id is *idle* if it is greater than every id used in an OPEN so far, or
is even. DATA, CREDIT or RESET on an idle stream is a connection error PROTOCOL.

For a closed stream, it matters how it closed:

| frame  | closed normally        | closed by peer reset   | closed by server reset |
|--------|------------------------|------------------------|------------------------|
| DATA   | conn. error STREAM_CLOSED | conn. error STREAM_CLOSED | accounted as in 5.1, discarded |
| CREDIT | ignored                | conn. error STREAM_CLOSED | ignored |
| RESET  | ignored                | ignored                | ignored |

A skipped id counts as closed normally. A stream that closed normally and on
which the server later has nothing to do stays "closed normally"; `Reset` cannot
change that.

For DATA on a stream closed by server reset, the padding must still be well
formed (step 2 above).

### 5.5 CREDIT from the peer

The server keeps a send window for the connection (starts at 65535) and per
stream (starts at the peer's INITIAL_WINDOW when the OPEN is processed). CREDIT
adds its increment to one of them (stream id 0 is the connection).

- Increment 0, or a window exceeding 2^31-1 after adding: on the connection, a
  connection error (PROTOCOL for 0, FLOW for overflow); on a stream, a stream
  error with the same code. A rejected increment is not added.
- The closed-stream table (5.4) is applied first, so a bad increment on a closed
  stream is handled by the table alone.

## 6. PING, PONG, BYE

PING is answered with a PONG carrying the same 8 bytes. PONG is ignored.

BYE from the peer raises a bye event with the last id and code. After it, any
OPEN is a connection error PROTOCOL. Everything else continues.

## 7. Connection errors

The server queues BYE with the highest stream id for which it raised an open
event (0 if none) and the code, raises an error event with the code, and from
then on ignores all input. It writes no more DATA. Control frames already queued
are still written, followed by the BYE. `Send`, `Consume`, `Reset` and
`UpdateSettings` return errors.

## 8. Writing

`Send(id, data, end)` queues data on a stream. It returns an error, and queues
nothing, if the stream is closed or was never opened, if an END was already
queued, or after a connection error. Data may be empty.

`Pull(max)` returns the next bytes to write: a concatenation of whole frames,
at most `max` bytes in total. Frames returned are gone.

**Control frames** (everything but DATA) wait in one queue in the order they were
queued, except that a PONG is placed ahead of every queued frame that is not a
HELLO or a PONG. `Pull` writes control frames from the front while they fit. If
the next control frame does not fit, `Pull` returns without writing any DATA.

**DATA** is written only when the control queue is empty. The server keeps the
open streams in a rotation; a stream joins at the back when its OPEN is accepted
and leaves when it closes. A stream is *ready* if

- it has queued data, its send window is positive and the connection send window
  is positive; or
- it has no queued data but a queued END (an empty DATA frame needs no window).

Repeatedly: take the first ready stream in rotation order. Its frame's payload
length is the smallest of: queued bytes, stream send window, connection send
window, the peer's MAX_FRAME, and the room left in `max` after an 8-byte header.
(For an END with no queued data the length is 0.) If there is no room for the
header, or the stream has queued data but the length would be less than 1, stop;
do not look for another stream. Write the frame, with END if this frame empties
the queue and END is queued. Subtract the length from both send windows. Move the
stream to the back of the rotation, whether or not it has more to send. The
server never pads.

Writing END closes the server's direction; if the peer's direction has ended too,
the stream is closed normally.

## 9. Events

Events are returned by `Feed` in the order they happen: open (id, metadata, end
flag), data (id, bytes), end (id), reset (id, code), bye (id, code), error
(code). An OPEN with END raises only the open event, with its end flag set.
`Feed` accepts input split at any byte boundary. A stream error caused by `Feed`
raises its reset event from that `Feed` call. `Reset` called by the application
raises no event.

## 10. Cost

A server may hold hundreds of thousands of open streams (MAX_STREAMS is set
accordingly), and a peer may send any frame as often as it likes, SETTINGS that
move INITIAL_WINDOW up and down included. No inbound frame, no `Send`, `Consume`,
`Reset` or `UpdateSettings`, and no single frame written by `Pull` may take time
that grows linearly with the number of streams (amortised over a few calls is no
better: a peer can repeat the worst case for ever). Nor may cost grow linearly
with the number of queued control frames or, per call to `Feed`, with the bytes
already buffered for an incomplete frame.
