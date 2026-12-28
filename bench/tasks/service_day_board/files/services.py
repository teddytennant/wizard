from typing import NamedTuple
from datetime import date, timedelta


class Trip(NamedTuple):
    code: str
    first: date
    last: date
    days: tuple
    stops: tuple


def dates(trip, exceptions):
    day = trip.first
    while day <= trip.last:
        if day.weekday() in trip.days:
            yield day
        day += timedelta(days=1)
