"""A small spreadsheet engine. See README.md for what it promises."""

from .errors import Error
from .workbook import Sheet

__all__ = ["Sheet", "Error"]
