#!/usr/bin/env python3
"""Terminal fire in half blocks. Space switches red/blue, q quits."""
import os
import random
import select
import shutil
import signal
import sys
import termios
import time
import tty

FPS = 30
LEVELS = 37
RED = [(0, 0, 0), (90, 10, 0), (200, 40, 0), (250, 130, 10), (255, 210, 70), (255, 255, 220)]
BLUE = [(0, 0, 0), (5, 15, 90), (10, 60, 200), (20, 140, 250), (110, 215, 255), (235, 252, 255)]


def ramp(stops):
    out = []
    for i in range(LEVELS):
        pos = i / (LEVELS - 1) * (len(stops) - 1)
        k = min(int(pos), len(stops) - 2)
        f = pos - k
        out.append(tuple(round(a + (b - a) * f) for a, b in zip(stops[k], stops[k + 1])))
    return out


PALETTES = [ramp(RED), ramp(BLUE)]


def new_grid(w, h):
    """Rows top to bottom; the last row is the constant heat source."""
    return [[0] * w for _ in range(h - 1)] + [[LEVELS - 1] * w]


def step(grid):
    w, h = len(grid[0]), len(grid)
    # Scale cooling to height so flames fill about the same share of any window.
    cool = min(1.0, 1.3 * (LEVELS - 1) / h) * 2
    rnd = random.random
    for y in range(h - 1):
        below = grid[y + 1]
        grid[y] = [
            max(0, below[(x + int(rnd() * 3) - 1) % w] - int(rnd() * cool + rnd()))
            if below[x] or below[x - 1] or below[(x + 1) % w] else 0
            for x in range(w)
        ]


def render(grid, palette):
    """Each cell is an upper half block: foreground is the top pixel, background the bottom."""
    fg = ["\x1b[38;2;%d;%d;%dm" % c for c in palette]
    bg = ["\x1b[48;2;%d;%d;%dm" % c for c in palette]
    out = ["\x1b[H"]
    for y in range(0, len(grid), 2):
        last_t = last_b = None
        out.append("\x1b[%d;1H" % (y // 2 + 1))
        for t, b in zip(grid[y], grid[y + 1]):
            if t != last_t:
                out.append(fg[t])
                last_t = t
            if b != last_b:
                out.append(bg[b])
                last_b = b
            out.append("\u2580")
    out.append("\x1b[0m")
    return "".join(out)


def main():
    if not (sys.stdin.isatty() and sys.stdout.isatty()):
        sys.exit("fire.py needs an interactive terminal")
    fd = sys.stdin.fileno()
    saved = termios.tcgetattr(fd)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    size = grid = None
    color = 0
    try:
        tty.setcbreak(fd)
        sys.stdout.write("\x1b[?1049h\x1b[?25l\x1b[?7l")
        while True:
            start = time.monotonic()
            now = shutil.get_terminal_size()
            if now != size:
                size = now
                grid = new_grid(max(1, size.columns), max(1, size.lines) * 2)
                sys.stdout.write("\x1b[0m\x1b[2J")
            step(grid)
            sys.stdout.write(render(grid, PALETTES[color]))
            sys.stdout.flush()
            wait = max(0, 1 / FPS - (time.monotonic() - start))
            if select.select([fd], [], [], wait)[0]:
                keys = os.read(fd, 64)
                if not keys or b"q" in keys:
                    break
                color = (color + keys.count(b" ")) % len(PALETTES)
                time.sleep(max(0, 1 / FPS - (time.monotonic() - start)))
    except KeyboardInterrupt:
        pass
    finally:
        sys.stdout.write("\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l")
        sys.stdout.flush()
        termios.tcsetattr(fd, termios.TCSADRAIN, saved)


if __name__ == "__main__":
    main()
