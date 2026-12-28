Fix schedule(jobs, wash, setup, low, high) in kiln.py. Partition the
ordered job list into consecutive nonempty kiln runs without reordering or
splitting. Each (mass, glaze, dwell) job has positive mass and dwell, and a
string glaze ID. A run must have total mass in [low,high] inclusive. Charge
setup PLUS the maximum dwell in the run PLUS wash[g] once per distinct glaze
g in that run (again if used in another run). wash is a dict covering all IDs.
All numeric inputs are integers up to 10**12, 1 <= low <= high, fees >= 0.

Return None if impossible. Otherwise return (minimum total charge, number of
minimum-charge partitions modulo 1_000_000_007, ends). ends is the lexicographically
LARGEST list of exclusive end indices among all minimum-charge partitions
(zero-based slicing, include len(jobs) for nonempty input). Count every distinct
cut list before tie-breaking. Empty input gives (0,1,[]). Don't modify inputs.
Handle 50,000 jobs in O(n log n) time and O(n) space even if most intervals fit.
Run kiln.py for a plant regression.
Work only in this directory. Use Python 3 standard library. Change only kiln.py. Verify your work. No network.
