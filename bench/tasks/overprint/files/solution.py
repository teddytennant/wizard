def layers(rectangles):
    area = perimeter = 0
    for left, bottom, right, top in set(rectangles):
        w, h = right - left, top - bottom
        area += w * h
        perimeter += 2 * (w + h)
    return (area, perimeter), (0, 0)
