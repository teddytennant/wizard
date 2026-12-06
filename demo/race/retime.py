#!/usr/bin/env python3
"""VHS captures a screenshot every ~25-60 ms, not every 1/60 s, and then plays the frames back at
the Framerate it was told, so its own mp4 runs several times too fast. The frame files it leaves in
the Output directory carry the real capture time (mtime), so rebuild a real-time video from them.

usage: retime.py FRAMES_DIR OUT_MP4 OUT_TABLE_JSON FPS W H
"""
import json, os, subprocess, sys, statistics
d, out, table = [os.path.abspath(a) for a in sys.argv[1:4]]
fps = int(sys.argv[4]) if len(sys.argv) > 4 else 60
W, H = int(sys.argv[5]), int(sys.argv[6])
names = sorted(f for f in os.listdir(d) if f.startswith('frame-text-'))
# A screenshot taken while the page is mid-repaint (a program switching to the alternate screen makes
# tmux redraw the whole client) comes out blank: a PNG far smaller than both neighbours. Drop those,
# the previous frame stays up until the next good one.
sz = [os.path.getsize(os.path.join(d, f)) for f in names]
bad = {i for i in range(1, len(names) - 1) if sz[i] < 0.5 * min(sz[i - 1], sz[i + 1])}
names = [n for i, n in enumerate(names) if i not in bad]
ts = [os.stat(os.path.join(d, f)).st_mtime_ns for f in names]
assert all(b >= a for a, b in zip(ts, ts[1:]))
gaps = [b - a for a, b in zip(ts, ts[1:])]
last = int(statistics.median(gaps)) if gaps else 40_000_000
dur = [g / 1e9 for g in gaps] + [last / 1e9]
for kind in ('text', 'cursor'):
    with open(os.path.join(d, kind + '.ffconcat'), 'w') as f:
        f.write('ffconcat version 1.0\n')
        for n, du in zip(names, dur):
            f.write("file '%s'\nduration %.6f\n" % (os.path.join(d, n.replace('text', kind)), du))
        f.write("file '%s'\n" % os.path.join(d, names[-1].replace('text', kind)))
subprocess.run(['ffmpeg', '-v', 'error', '-y', '-f', 'concat', '-safe', '0', '-i', os.path.join(d, 'text.ffconcat'),
                '-f', 'concat', '-safe', '0', '-i', os.path.join(d, 'cursor.ffconcat'),
                '-filter_complex', '[0][1]overlay,pad=%d:%d:(ow-iw)/2:(oh-ih)/2:color=0x1a1a17,fps=%d,format=yuv420p' % (W, H, fps),
                '-c:v', 'libx264', '-crf', '17', '-preset', 'medium', '-r', str(fps), out], check=True)
json.dump({'t0_wall_ns': ts[0], 'frames': len(ts), 'dropped_blank': len(bad), 'rel_ms': [round((t - ts[0]) / 1e6, 2) for t in ts],
           'median_gap_ms': statistics.median(gaps) / 1e6, 'mean_fps': (len(ts) - 1) / ((ts[-1] - ts[0]) / 1e9)},
          open(table, 'w'))
print('dropped blank frames', len(bad), 'kept frames', len(ts), 'span %.2fs' % ((ts[-1] - ts[0]) / 1e9), 'median gap %.1f ms' % (statistics.median(gaps) / 1e6))
