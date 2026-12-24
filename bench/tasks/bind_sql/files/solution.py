import re


def bind(sql, params):
    values = []

    def replace(match):
        values.append(params.get(match.group(1)))
        return "?"

    return re.sub(r":(\w+)", replace, sql), values
