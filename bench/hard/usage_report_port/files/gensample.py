import random, sys
from pathlib import Path

out = Path(sys.argv[1] if len(sys.argv) > 1 else "sample")
out.mkdir(parents=True, exist_ok=True)
r = random.Random(7)
keys = [f"k{i:03}" for i in range(40)]
(out / "accounts.txt").write_text("# key name plan discount\n" + "".join(
    f"{k}  co-{k}\t{r.choice(['free', 'pro', 'ent', 'Pro'])} {r.choice(['', '10', '2.5%'])}\n" for k in keys[:36]))
for day in (1, 2, 3):
    lines = []
    for i in range(6000):
        lines.append(" ".join([
            f"r{day}-{r.randrange(50000)}", f"2025-03-0{day}T{r.randrange(24):02}:{r.randrange(60):02}:00Z",
            r.choice(keys), r.choice(["GET", "get", "POST"]),
            r.choice(["/v1/items", "/v1/items/42", "/v1/users/7/orders/", "/search?q=a", "/", "/v2/upload"]),
            r.choice(["200", "201", "204", "304", "404", "429", "500", "503"]),
            str(r.choice([0, 512, 2048, 77777, 1000000])), str(r.randrange(3000))]))
    (out / f"day{day}.log").write_text("\n".join(lines) + "\n")
