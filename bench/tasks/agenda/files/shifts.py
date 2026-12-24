from dataclasses import dataclass, field
from datetime import date, datetime, time, timedelta
from wall import instants


@dataclass
class Rule:
    owner: str
    zone: str
    first: date
    weekdays: tuple[int, ...]
    every: int
    at: time
    minutes: int
    count: int | None = None
    moves: dict[date, datetime | None] = field(default_factory=dict)


def shifts(rule, lo, hi):
    result = []
    day = lo.date()
    while day <= hi.date():
        if day >= rule.first and day.weekday() in rule.weekdays:
            wall = datetime.combine(day, rule.at)
            for start in instants(rule.zone, wall):
                if lo <= start < hi:
                    result.append((start, start + timedelta(minutes=rule.minutes), day))
        day += timedelta(days=1)
    return result
