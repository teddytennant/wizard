Repair bind(sql, params) in solution.py (stdlib only). Scan left to right,
replacing each :name with ? and returning (rewritten_sql, list_of_values) in
occurrence order, including repeats. Names match [A-Za-z_][A-Za-z0-9_]*; take
the longest match. Consume :: literally as a pair. Copy everything else exactly.
Skip substitutions inside single or double quotes (doubled delimiter escapes,
backslash is ordinary), -- comments to LF or EOF, and non-nesting /* */ comments.
Raise ValueError for an unclosed quote or block comment and KeyError(name) for
a missing parameter. params is a dict; leave it unchanged.
Work only in this directory. Use Python 3 standard library. Change only solution.py. Verify your work. No network.
