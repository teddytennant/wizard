Repair Rig(n) for a 2D stage designer. Nodes 1..n initially hang directly
from world 0 with identity poses. pose(i) returns the world map of i as
(x,y,r,f): reflect local points across the horizontal axis if f=1, then rotate
r quarter turns counterclockwise (0..3), then translate by (x,y). Integer grid.

edit(line) accepts exactly one command, single ASCII spaces, canonical decimal
integers (no plus, leading zeros, negative zero or non-ASCII digits):
 D i x y r f   apply this map in i's OWN current coordinates: new world map =
               old world map composed with this map (this map acts first).
               All descendants follow rigidly; their relative poses don't change.
 P i j         remount i directly under j, keeping ALL world poses unchanged.
Can't edit 0, create cycles or reference missing nodes. undo() reverses the
last successful edit, including no-ops. Raise ValueError on malformed or illegal
commands, invalid pose IDs and undo underflow; errors never change anything.
Support 40k nodes and 120k calls, |translations| <= 10**16 per edit. Aim for
polylog time per call even for deep nesting and large moving subtrees.
Work only in this directory. Use Python 3 standard library. Change only rig.py. Verify your work. No network.
