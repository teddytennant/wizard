Fix proof(text, rules) in glossary.py. An editor previews scoped
terminology rules. Tokenize each string into maximal runs of characters
that are alphanumeric (Python str.isalnum) or underscore. Apply str.casefold()
to each WHOLE token after splitting; no other normalization. Separators
never matter for comparison. All offsets index the original Python text.

rules is a list of (phrase, lo, hi, priority) tuples; IDs are zero-based
indices. A hit is an exact consecutive sequence of whole tokens matching
all tokens of phrase (always >=1), from first token start s to last token
exclusive end e. Require lo <= s and e <= hi. Never split tokens at scope
edges. At EVERY start with hits pick most tokens, then highest priority,
then lowest ID. Return a list in increasing start order of (s, winning e,
winning ID, total hits at s including losers and duplicates). Include
all overlapping starts. Don't modify rules.

Valid half-open scopes within text; integer priorities in [-10**9,10**9].
Up to 200k text tokens, 50k rules and 3 million characters total including
phrases. Near-linear time and space (log factors OK), independent of raw
hit count; even checking all prefixes per start is too slow. Run glossary.py
for a proofing regression.
Work only in this directory. Use Python 3 standard library. Change only glossary.py. Verify your work. No network.
