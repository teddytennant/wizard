Repair connection pricing and the freight desk's itinerary index in
hub.py and quotes.py. Follow the repo conventions in AGENTS.md. Run quotes.py.
Legs are (origin, destination, departure, arrival, carrier, fare) tuples.
Station and carrier codes are strings. Integer minutes on one timeline,
departure < arrival. handling maps each station to (handling minutes, storage
limit in minutes, handling fee). All durations and costs are nonnegative ints.

hub.charge(inbound, outbound, handling) returns the transfer fee, or None
if stations don't match or the connection isn't legal. Handling and storage
both start on arrival at the connecting station.

quotes.index(legs, origin, ready, handling) returns a list in input order.
For EACH leg find the best itinerary ending with that exact leg, starting
at origin no earlier than ready. First boarding has no fee or time limit;
later boardings require legal connections. Revisits allowed. Minimize total
fare plus fees, then number of legs, then apply the repo's quote tie-break.
Return (total cost, leg count, preceding leg ID or None) per leg, or None if
unreachable. IDs index the unsorted input list from zero. Don't mutate inputs.
Handle up to 100k legs in near-linear time and space (log factors OK), even
at a busy hub with billions of possible connections.
Work only in this directory. Use Python 3 standard library. Change only hub.py, quotes.py. Verify your work. No network.
