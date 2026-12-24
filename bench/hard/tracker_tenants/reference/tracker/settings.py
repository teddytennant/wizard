import json

from .db import dumps

DEFAULTS = {"seat_cents": 900, "currency": "USD", "max_open_per_user": 5, "digest": True, "stale_days": 14}


class Settings:
    _cache = {}

    def __init__(self, db):
        self.db = db

    def get(self, key):
        cached = self._cache.get((self.db.path, self.db.tenant, key))
        if cached is None:
            row = self.db.one("SELECT value FROM settings WHERE tenant = ? AND key = ?", key)
            cached = self._cache[(self.db.path, self.db.tenant, key)] = json.loads(row[0]) if row else DEFAULTS[key]
        return cached

    def set(self, key, value):
        if key not in DEFAULTS or type(value) is not type(DEFAULTS[key]):
            raise KeyError(key)
        self.db.run("INSERT INTO settings VALUES (?, ?, ?) ON CONFLICT (tenant, key) DO UPDATE SET value = excluded.value",
                    key, dumps(value))
        self._cache.pop((self.db.path, self.db.tenant, key), None)
