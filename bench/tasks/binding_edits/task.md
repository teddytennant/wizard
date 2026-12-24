Repair script refactoring across syntax.py and rename.py. Run rename.py.
Source is Unicode without surrogates. All offsets are zero-based UTF-8 byte
positions. Case sensitive. Ignore spaces, tabs, CR, LF, // comments to LF or
EOF, and nesting /* ... */ comments between tokens. IDs use longest match
[A-Za-z_][A-Za-z_0-9]* except reserved let. Strings are double quoted; a
backslash inside consumes the next character literally; newlines allowed.

program = statement*
statement = '{' program '}' | 'let' ID '=' expr ';' | expr ';'
expr = atom ('.' ID | '(' [expr (',' expr)*] ')')*
atom = ID | string | '(' expr ')'

bindings(text) returns a dict from each variable token's start to its binding
(declaration ID's start). Include declaration IDs bound to themselves; use
None for free references. IDs after dots are fields, NOT variables. A let
shadows earlier bindings from AFTER its semicolon to the end of the enclosing
block/program. Redeclarations in one scope are legal.

rename(text, edits) takes a dict from declaration OR bound reference starts
to new ID strings. Simultaneously rename each selected binding and ALL its
references; preserve every other character. Multiple requests for the same
binding must agree. Reject invalid targets, names, disagreements or ANY change
of resolution (compare declaration identities, including references which
were free). Swaps and harmless shadowing are fine. Return the new text. All
errors including malformed source in either API raise ValueError. Linear work;
assume syntactic nesting at most 60.
Work only in this directory. Use Python 3 standard library. Change only syntax.py, rename.py. Verify your work. No network.
