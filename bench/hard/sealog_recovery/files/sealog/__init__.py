"""sealog: an append-only key-value log. See FORMAT.md."""
from .store import Result, Store
from .v1 import read_v1
from .v2 import Reader, recover

__all__ = ["Result", "Store", "read_v1", "Reader", "recover"]
