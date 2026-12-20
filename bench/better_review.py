"""Extract usage from Wizard run folders without publishing transcripts."""

import json
from pathlib import Path
import sys
from better import MODELS


def summarize(path):
    row = json.loads(path.read_text())
    rows = [
        r["message"]
        for r in map(json.loads, (path.parent / "events").open())
        if r["type"] == "assistant"
    ]
    if not rows:
        return row
    first = rows[0]["usage"]
    row["first_input"] = sum(
        first[k]
        for k in (
            "input_tokens",
            "cache_creation_input_tokens",
            "cache_read_input_tokens",
        )
    )
    if row["task"] == "ledger":
        row["agent_calls"] = sum(
            b.get("name") == "Agent" for m in rows for b in m["content"]
        )
        journal = path.parent / "state/usage.jsonl"
        if journal.exists():
            row["journal_usd"] = round(
                sum(r["cost_usd"] for r in map(json.loads, journal.open())), 6
            )
    if row["task"].startswith(("forget", "keep")):
        actions = [m["content"][0].get("input", {}) for m in rows[:13]]
        expected = "forget" if row["task"].startswith("forget") else "list"
        if (
            len(actions) != 13
            or actions[6].get("action") != "list"
            or actions[7].get("action") != expected
            or [a.get("command") for a in actions[8:]]
            != [f"echo {i}" for i in range(1, 6)]
        ):
            raise ValueError(f"unmatched sequence in {path}")
        window = [r["usage"] for r in rows[8:13]]
        keys = [
            "input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "output_tokens",
        ]
        row["window_tokens"] = [[u[k] for k in keys] for u in window]
        row["window_usd"] = round(
            sum(
                x * y
                for counts in row["window_tokens"]
                for x, y in zip(counts, MODELS[row["model"]][-1])
            )
            / 1e6,
            6,
        )
    return row


if __name__ == "__main__":
    for arg in sys.argv[1:]:
        for path in sorted(Path(arg).glob("*/result.json")):
            print(json.dumps(dict(batch=Path(arg).name, **summarize(path))))
