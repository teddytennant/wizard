python3 -B - <<'PY'
from head import head
xs = [1, 2, 3]
for n in range(-4, 5):
    assert head(xs, n) == [1, 2, 3][:n]
    assert xs == [1, 2, 3]
PY
