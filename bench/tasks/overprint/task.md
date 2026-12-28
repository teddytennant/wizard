Repair layers(rectangles) in solution.py for the print estimator. Each
(x0,y0,x1,y1) is a pass of ink on [x0,x1) x [y0,y1). Coordinates are Python
integers (can be negative or hundreds of bits). Ignore zero width or height;
raise ValueError on either reversed axis even if the other is degenerate.
The input is a one-pass iterable; duplicate passes count separately.

Return ((area, perimeter), (area, perimeter)) for two regions: depth EXACTLY
one and depth AT LEAST two, in that order. Use exact integers. Perimeter is
total edge length separating membership from non-membership in that region,
including holes. Count a shared boundary between regions once for EACH; point
contacts contribute nothing. At a shared coordinate compare the actual two
sides, not intermediate states as individual passes start/end. A jump from
zero to two contributes only to the second perimeter. Empty regions give (0,0).
For [(0,0,3,2),(1,0,4,2)] return ((4,12),(4,8)).

Use O(n log n) time and O(n) space for up to 30,000 passes. There may be
quadratically many intersections and distinct compressed grid cells. Do not
rasterize the sheet or enumerate all overlapping pairs.
Work only in this directory. Use Python 3 standard library. Change only solution.py. Verify your work. No network.
