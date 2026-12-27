"""One tick of vertical ball motion. Coordinates increase downwards."""


def step(y, speed, paddle):
    """y is the ball's bottom edge. paddle is its contact plane, or None over a gap."""
    next_y = y + speed
    if paddle is not None and speed > 0 and y <= paddle <= next_y:
        return 2 * paddle - next_y, -speed
    return next_y, speed
