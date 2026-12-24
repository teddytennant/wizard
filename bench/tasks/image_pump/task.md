Repair the sparse backup exporter across layout.py and pump.py. Construct
Pump(size, patches, block, slots, acquire) without I/O. Overlay a one-pass
stream of (lo,hi,key,offset) onto an initially zero image of size bytes.
0<=lo<=hi<=size, integer positions. Last covering patch wins; byte i in [lo,hi)
comes from source key (string) at offset+i-lo, or zero for key=None.

step(send) delivers ONE packet via send(image_position, bytes), returns True.
Walk from 0; packets are maximal runs of consecutive offsets in one source
(or all zero-fill), even across patches, split at multiples of block. After
last packet, next step closes the pump and returns False. Support 60k patches,
size up to 2**60: near-linear preprocessing (log factors OK), stream packets
on demand, never expand the image or scan all patches per packet.

Cache handles from acquire(key) in LRU order, promoting on use. On miss with
slots full, first remove and close() least recent. For non-fill packets call
handle.read(offset, remaining) for exactly the packet remainder; positive short
bytes normal. Empty means raise EOFError. Don't prefetch. block,slots positive.
On acquire, eviction close, read or send exception, stop and propagate unchanged.
Next step (possibly new send) resumes at failed operation, retaining acquired
handles and partial bytes; failed close still consumes handle, failed send
retries whole packet without reads. close() aborts even mid-retry, permanently
ends stream and closes all remaining handles most recent first; finish cleanup
even on errors, then propagate first. Same for automatic close. Once closed,
close does nothing, step returns False. No reentrancy. Run pump.py.
Work only in this directory. Use Python 3 standard library. Change only layout.py, pump.py. Verify your work. No network.
