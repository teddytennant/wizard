Repair Tape() in piano.py. play(data: bytes) appends one take (zero or
more whole MIDI track events), returning just that take's bytes with redundant
status bytes omitted. Each event starts with delta ticks: shortest big-endian
base-128 VLQ, continuation bit 128, 1..4 bytes. Then:
* 9c key velocity (hex status, channel c=0..15): start a voice; velocity 0
  means release. 8c key velocity releases regardless of velocity. Release the
  oldest still-down voice on that channel/key; unmatched release is illegal.
* Bc 64 value (controller decimal 64): sustain on that channel iff value>=64.
  Released voices sound until pedal off if sustained; retrigger never cuts them.
* FF 51 03 then positive 3-byte big-endian tempo. No other events supported.
Channel data bytes are 0..127. Channel status may be omitted iff same as last
(including across takes); tempo clears running status. Don't rewrite releases.

clock() -> (elapsed,tempo,status byte or None). Start (0,500000,None), pedals
up. Elapsed in 1/480 microseconds: add delta times PRE-event tempo exactly.
voices(channel,key) -> (down count, sum of sounding velocities, earliest still
sounding start elapsed or None); query inputs valid. undo() rolls back one
successful play. Malformed input, illegal events or empty history on undo:
ValueError, no effects, even on running status. Support 100k events/calls in
near-linear time and space plus voices silenced, including long held chords.
Work only in this directory. Use Python 3 standard library. Change only piano.py. Verify your work. No network.
