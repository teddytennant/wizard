from datetime import timezone
from zoneinfo import ZoneInfo


def instants(zone, local):
    aware = local.replace(tzinfo=ZoneInfo(zone))
    return (aware.astimezone(timezone.utc),)
