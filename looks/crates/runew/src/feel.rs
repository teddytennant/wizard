//! Motion: the reel that spins while a turn runs, the counters that roll, and the payout line
//! that lands when it ends.
//!
//! Everything here is a pure function of elapsed milliseconds and a seed, so it draws the same
//! frame in a test as on screen, and nothing ever waits for an animation: input, output and
//! the next prompt go through whatever frame happens to be showing. Reduced motion shows each
//! thing's resting state.

use std::time::Duration;

/// One frame is about this long. The loop wakes at this rate only while something moves.
pub const TICK: Duration = Duration::from_millis(80);

/// The words a turn rolls. Present for the running line, past for the payout. A turn rolls one
/// when it starts and keeps it.
pub const VERBS: &[(&str, &str)] = &[
    ("Scrying", "Scried"),
    ("Divining", "Divined"),
    ("Charming", "Charmed"),
    ("Hexing", "Hexed"),
    ("Warding", "Warded"),
    ("Kindling", "Kindled"),
    ("Distilling", "Distilled"),
    ("Etching", "Etched"),
    ("Gilding", "Gilded"),
    ("Tempering", "Tempered"),
    ("Annealing", "Annealed"),
    ("Smelting", "Smelted"),
    ("Steeping", "Steeped"),
    ("Infusing", "Infused"),
    ("Decanting", "Decanted"),
    ("Stirring", "Stirred"),
    ("Grinding", "Ground"),
    ("Burnishing", "Burnished"),
    ("Whittling", "Whittled"),
    ("Carving", "Carved"),
    ("Chiseling", "Chiseled"),
    ("Knitting", "Knitted"),
    ("Braiding", "Braided"),
    ("Tending", "Tended"),
    ("Kneading", "Kneaded"),
    ("Glazing", "Glazed"),
    ("Sculpting", "Sculpted"),
    ("Sanding", "Sanded"),
    ("Lacquering", "Lacquered"),
    ("Varnishing", "Varnished"),
    ("Inking", "Inked"),
    ("Illuminating", "Illuminated"),
    ("Alchemizing", "Alchemized"),
    ("Enchanting", "Enchanted"),
    ("Bewitching", "Bewitched"),
    ("Beguiling", "Beguiled"),
    ("Mesmerizing", "Mesmerized"),
    ("Spellcasting", "Spellcast"),
    ("Runecasting", "Runecast"),
    ("Stargazing", "Stargazed"),
    ("Dowsing", "Dowsed"),
    ("Auguring", "Augured"),
    ("Prophesying", "Prophesied"),
    ("Foretelling", "Foretold"),
    ("Foreseeing", "Foreseen"),
    ("Soothsaying", "Soothsaid"),
    ("Levitating", "Levitated"),
    ("Shapeshifting", "Shapeshifted"),
    ("Hallowing", "Hallowed"),
    ("Consecrating", "Consecrated"),
    ("Anointing", "Anointed"),
    ("Smoldering", "Smoldered"),
    ("Glimmering", "Glimmered"),
    ("Gleaming", "Gleamed"),
    ("Sparkling", "Sparkled"),
    ("Twinkling", "Twinkled"),
    ("Flickering", "Flickered"),
    ("Shimmering", "Shimmered"),
    ("Thrumming", "Thrummed"),
    ("Humming", "Hummed"),
    ("Chanting", "Chanted"),
    ("Murmuring", "Murmured"),
    ("Intoning", "Intoned"),
    ("Incanting", "Incanted"),
    ("Riddling", "Riddled"),
    ("Rhyming", "Rhymed"),
    ("Dovetailing", "Dovetailed"),
    ("Mortising", "Mortised"),
    ("Reeling", "Reeled"),
    ("Winding", "Wound"),
    ("Coiling", "Coiled"),
    ("Lacing", "Laced"),
    ("Beading", "Beaded"),
    ("Embroidering", "Embroidered"),
    ("Quilting", "Quilted"),
    ("Dyeing", "Dyed"),
    ("Tanning", "Tanned"),
    ("Pickling", "Pickled"),
    ("Candying", "Candied"),
    ("Bottling", "Bottled"),
    ("Corking", "Corked"),
    ("Ripening", "Ripened"),
    ("Sprouting", "Sprouted"),
    ("Blooming", "Bloomed"),
    ("Sowing", "Sown"),
    ("Evaporating", "Evaporated"),
    ("Crystallizing", "Crystallized"),
    ("Fermenting", "Fermented"),
    ("Leavening", "Leavened"),
    ("Roasting", "Roasted"),
    ("Toasting", "Toasted"),
    ("Searing", "Seared"),
    ("Basting", "Basted"),
    ("Seasoning", "Seasoned"),
    ("Garnishing", "Garnished"),
    ("Plating", "Plated"),
    ("Whisking", "Whisked"),
    ("Braising", "Braised"),
    ("Poaching", "Poached"),
    ("Engraving", "Engraved"),
    ("Embossing", "Embossed"),
    ("Caramelizing", "Caramelized"),
    ("Marinating", "Marinated"),
    ("Drizzling", "Drizzled"),
    ("Frosting", "Frosted"),
    ("Buttering", "Buttered"),
    ("Zesting", "Zested"),
    ("Mulling", "Mulled"),
    ("Musing", "Mused"),
    ("Daydreaming", "Daydreamed"),
    ("Wandering", "Wandered"),
    ("Meandering", "Meandered"),
    ("Drifting", "Drifted"),
    ("Strolling", "Strolled"),
    ("Sauntering", "Sauntered"),
    ("Ambling", "Ambled"),
    ("Rambling", "Rambled"),
    ("Whistling", "Whistled"),
    ("Yodeling", "Yodeled"),
    ("Crooning", "Crooned"),
    ("Serenading", "Serenaded"),
    ("Juggling", "Juggled"),
    ("Waltzing", "Waltzed"),
    ("Twirling", "Twirled"),
    ("Pirouetting", "Pirouetted"),
    ("Tiptoeing", "Tiptoed"),
    ("Swooping", "Swooped"),
    ("Soaring", "Soared"),
    ("Gliding", "Glided"),
    ("Floating", "Floated"),
    ("Bobbing", "Bobbed"),
    ("Paddling", "Paddled"),
    ("Sailing", "Sailed"),
    ("Rowing", "Rowed"),
    ("Glowing", "Glowed"),
    ("Basking", "Basked"),
    ("Lounging", "Lounged"),
    ("Dozing", "Dozed"),
    ("Yawning", "Yawned"),
    ("Giggling", "Giggled"),
    ("Chuckling", "Chuckled"),
    ("Grinning", "Grinned"),
    ("Galloping", "Galloped"),
    ("Trotting", "Trotted"),
    ("Prancing", "Pranced"),
    ("Frolicking", "Frolicked"),
    ("Gamboling", "Gamboled"),
    ("Hopping", "Hopped"),
    ("Splashing", "Splashed"),
    ("Puddling", "Puddled"),
    ("Snowballing", "Snowballed"),
    ("Sledding", "Sledded"),
    ("Skating", "Skated"),
    ("Cartwheeling", "Cartwheeled"),
    ("Somersaulting", "Somersaulted"),
    ("Swaying", "Swayed"),
    ("Billowing", "Billowed"),
    ("Fluttering", "Fluttered"),
    ("Hovering", "Hovered"),
    ("Orbiting", "Orbited"),
    ("Moonwalking", "Moonwalked"),
    ("Cloudgazing", "Cloudgazed"),
    ("Beachcombing", "Beachcombed"),
    ("Stargliding", "Starglided"),
    ("Snoozing", "Snoozed"),
    ("Purring", "Purred"),
    ("Nuzzling", "Nuzzled"),
    ("Waddling", "Waddled"),
    ("Scampering", "Scampered"),
    ("Burrowing", "Burrowed"),
    ("Chirping", "Chirped"),
    ("Warbling", "Warbled"),
    ("Trilling", "Trilled"),
    ("Strumming", "Strummed"),
    ("Drumming", "Drummed"),
    ("Jiving", "Jived"),
    ("Tangoing", "Tangoed"),
    ("Boogieing", "Boogied"),
    ("Cavorting", "Cavorted"),
    ("Dallying", "Dallied"),
    ("Lollygagging", "Lollygagged"),
    ("Woolgathering", "Woolgathered"),
    ("Snorkeling", "Snorkeled"),
    ("Surfing", "Surfed"),
    ("Kiting", "Kited"),
    ("Ballooning", "Ballooned"),
];

/// The symbols on a reel. `◆` is a hit, `✕` a miss, `·` nothing to report.
/// The busy glyph: a moon turning through its phases. Nothing else on screen uses these.
pub const REEL: &[&str] = &["◐", "◓", "◑", "◒"];

/// The running glyph: one reel cell turning over.
pub fn spinner(ms: u64, reduced: bool) -> &'static str {
    if reduced {
        return "◐";
    }
    REEL[((ms / TICK.as_millis() as u64) % REEL.len() as u64) as usize]
}

/// A small deterministic mixer, so a seed picks the same verb every time.
pub fn mix(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51afd7ed558ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ceb9fe1a85ec53);
    x ^ (x >> 33)
}

/// A verb for a new turn: random, and not one of the `recent` ones, so the same word does
/// not come back for a long while.
pub fn pick_verb(seed: u64, recent: &[usize]) -> usize {
    let n = VERBS.len();
    let mut i = (mix(seed) % n as u64) as usize;
    for _ in 0..n {
        if !recent.contains(&i) {
            break;
        }
        i = (i + 1) % n;
    }
    i
}

/// The verb of a turn as it shows `ms` into the turn: for the first moments the reel turns
/// through others of the same width (so nothing beside it moves), then it lands on `idx`.
pub fn verb_at(idx: usize, seed: u64, ms: u64, reduced: bool) -> (&'static str, bool) {
    let landed = VERBS[idx % VERBS.len()].0;
    const SPIN_MS: u64 = 320;
    if reduced || ms >= SPIN_MS {
        return (landed, true);
    }
    let width = landed.chars().count();
    let same: Vec<&'static str> = VERBS
        .iter()
        .map(|v| v.0)
        .filter(|w| w.chars().count() == width && *w != landed)
        .collect();
    if same.is_empty() {
        return (landed, true);
    }
    let k = mix(seed ^ (ms / 80 + 1)) % same.len() as u64;
    (same[k as usize], false)
}

pub fn past(idx: usize) -> &'static str {
    VERBS[idx % VERBS.len()].1
}

/// Which column of `len` the shimmer's bright band is centered on, or `None` between sweeps.
pub fn shimmer(ms: u64, len: usize, reduced: bool) -> Option<usize> {
    if reduced || len == 0 {
        return None;
    }
    // one sweep across the word, then a rest as long as the sweep
    let period = (len as u64 + 6) * 45;
    let t = ms % (period * 2);
    (t < period)
        .then_some((t / 45) as usize)
        .filter(|&c| c < len + 3)
        .map(|c| c.saturating_sub(1))
}

/// A counter that rolls toward its target instead of jumping. Feed it the real value each
/// frame; [`Odometer::shown`] is what to draw.
#[derive(Clone, Debug, Default)]
pub struct Odometer {
    shown: f64,
    target: u64,
}

impl Odometer {
    pub fn set(&mut self, target: u64) {
        self.target = target;
        if (target as f64) < self.shown {
            self.shown = target as f64;
        }
    }

    /// Advance one frame.
    pub fn step(&mut self, reduced: bool) {
        let t = self.target as f64;
        if reduced {
            self.shown = t;
            return;
        }
        let gap = t - self.shown;
        if gap <= 0.5 {
            self.shown = t;
        } else {
            self.shown += (gap * 0.35).max(1.0);
        }
    }

    pub fn shown(&self) -> u64 {
        self.shown.round() as u64
    }

    pub fn rolling(&self) -> bool {
        self.shown() != self.target
    }

    pub fn target(&self) -> u64 {
        self.target
    }
}

/// `1234` as `1.2k`, `12345678` as `12.3M`.
pub fn compact(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => trim_point(format!("{:.1}", n as f64 / 1e3)) + "k",
        _ => trim_point(format!("{:.1}", n as f64 / 1e6)) + "M",
    }
}

fn trim_point(s: String) -> String {
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// `7s`, `1m 04s`, `2h 03m`.
pub fn duration(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}

/// How a turn came out, said by the one glyph the payout lands on. The words beside it carry
/// the facts; the glyph only says which kind of ending it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    /// It changed the code and every check it ran ends green.
    Jackpot,
    /// It finished, nothing left red.
    Clean,
    /// A check is still failing, or the turn failed.
    Red,
    /// You stopped it.
    Stopped,
}

impl Landing {
    pub fn glyph(self) -> &'static str {
        match self {
            Landing::Jackpot | Landing::Clean => "✦",
            Landing::Red => "✕",
            Landing::Stopped => "◼",
        }
    }
}

/// How a turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    Done,
    Stopped,
    Failed,
}

/// Where a turn lands. `passing`: a check passed after the last edit, and none is in doubt.
pub fn landing(edits: usize, passing: bool, still_red: usize, finished: Finish) -> Landing {
    match finished {
        Finish::Stopped => Landing::Stopped,
        Finish::Failed => Landing::Red,
        Finish::Done if still_red > 0 => Landing::Red,
        Finish::Done if edits > 0 && passing => Landing::Jackpot,
        Finish::Done => Landing::Clean,
    }
}

/// How long the glyph turns before it lands, in ms after the turn ended.
pub const LAND_MS: u64 = 320;

/// How long a jackpot's sweep takes to run along the line.
pub const SWEEP_MS: u64 = 420;

/// When a payout is done moving: a jackpot also waits for its sweep.
pub fn payout_ms(jackpot: bool) -> u64 {
    if jackpot {
        LAND_MS + SWEEP_MS + 60
    } else {
        LAND_MS + 200
    }
}

/// The column, from the start of the facts, a jackpot's sweep is at `ms` after the turn
/// ended, or `None` when there is no sweep or it is over.
pub fn sweep(ms: u64, width: usize, on: bool) -> Option<usize> {
    if !on || !(LAND_MS..LAND_MS + SWEEP_MS).contains(&ms) || width == 0 {
        return None;
    }
    Some(((ms - LAND_MS) * width as u64 / SWEEP_MS) as usize)
}

/// The payout's glyph `ms` after the turn ended: still turning, then where it landed.
pub fn landing_face(l: Landing, ms: u64, reduced: bool) -> (&'static str, bool) {
    if reduced || ms >= LAND_MS {
        return (l.glyph(), true);
    }
    (spinner(ms, false), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verb_holds_once_the_lever_settles_and_spins_at_its_own_width() {
        let idx = pick_verb(42, &[]);
        let (landed, held) = verb_at(idx, 42, 500, false);
        assert!(held);
        assert_eq!(landed, VERBS[idx].0);
        for ms in (0..320).step_by(20) {
            let (w, _) = verb_at(idx, 42, ms, false);
            assert_eq!(
                w.chars().count(),
                landed.chars().count(),
                "the spin keeps the width"
            );
        }
        assert!(verb_at(idx, 42, 0, true).1, "reduced motion lands at once");
    }

    /// The word heads the line that says what happened, next to its edits and checks. One
    /// that names something a coding turn does, or how it ended, reads as a fact.
    #[test]
    fn no_verb_reads_as_something_the_turn_did() {
        const CLAIMS: &[&str] = &[
            "align",
            "annotat",
            "assembl",
            "bind",
            "build",
            "built",
            "bundl",
            "cach",
            "calibrat",
            "catalog",
            "check",
            "cipher",
            "clarif",
            "clean",
            "collat",
            "commit",
            "compil",
            "compress",
            "condens",
            "cur",
            "darn",
            "debug",
            "decod",
            "delet",
            "deploy",
            "draft",
            "edit",
            "encod",
            "fett",
            "fil",
            "filter",
            "fix",
            "fold",
            "format",
            "gather",
            "graft",
            "hash",
            "heal",
            "index",
            "install",
            "invok",
            "join",
            "link",
            "lint",
            "load",
            "map",
            "measur",
            "mend",
            "merg",
            "migrat",
            "optimi",
            "parallel",
            "pars",
            "patch",
            "plot",
            "proof",
            "prov",
            "prun",
            "purif",
            "push",
            "read",
            "reap",
            "refactor",
            "refin",
            "releas",
            "render",
            "repair",
            "resolv",
            "restor",
            "review",
            "root",
            "run",
            "sav",
            "scan",
            "search",
            "seed",
            "ship",
            "solv",
            "sort",
            "splic",
            "stack",
            "test",
            "thread",
            "trac",
            "transcrib",
            "tun",
            "updat",
            "valid",
            "verif",
            "writ",
            "wrot",
        ];
        // it only shares letters with one of them
        const FINE: &[&str] = &["Runecasting"];
        for (now, past) in VERBS {
            for word in [now, past] {
                let w = word.to_lowercase();
                let hit = CLAIMS.iter().find(|c| w.starts_with(**c));
                assert!(
                    hit.is_none() || FINE.contains(now),
                    "{word} reads as {hit:?}"
                );
            }
        }
        assert!(
            VERBS.len() >= 90,
            "{} is too few not to repeat",
            VERBS.len()
        );
    }

    #[test]
    fn a_verb_does_not_come_back_while_it_is_recent() {
        let recent: Vec<usize> = (0..VERBS.len() - 1).collect();
        assert_eq!(pick_verb(7, &recent), VERBS.len() - 1);
    }

    #[test]
    fn every_verb_reads_as_a_word() {
        assert!(VERBS.len() >= 180, "{}", VERBS.len());
        let mut seen = std::collections::HashSet::new();
        for (now, past) in VERBS {
            assert!(seen.insert(*now), "{now} twice");
            assert!(now.chars().next().unwrap().is_uppercase(), "{now}");
            assert!(
                now[1..].chars().all(|c| c.is_lowercase() || c == '-'),
                "{now}"
            );
            assert!(now.ends_with("ing") || now.contains("ing-"), "{now}");
            assert!(!past.is_empty());
        }
    }

    #[test]
    fn odometer_rolls_up_and_lands() {
        let mut o = Odometer::default();
        o.set(1000);
        o.step(false);
        let first = o.shown();
        assert!(first > 0 && first < 1000);
        for _ in 0..60 {
            o.step(false);
        }
        assert_eq!(o.shown(), 1000);
        assert!(!o.rolling());
    }

    #[test]
    fn the_landing_says_how_the_turn_ended() {
        assert_eq!(landing(2, true, 0, Finish::Done), Landing::Jackpot);
        assert_eq!(landing(0, true, 1, Finish::Done), Landing::Red);
        assert_eq!(landing(0, false, 0, Finish::Done), Landing::Clean);
        assert_eq!(landing(1, false, 0, Finish::Done), Landing::Clean);
        assert_eq!(landing(2, true, 0, Finish::Stopped), Landing::Stopped);
        assert_eq!(landing(0, false, 0, Finish::Failed), Landing::Red);
    }

    #[test]
    fn a_sweep_runs_once_after_the_last_reel() {
        assert_eq!(sweep(LAND_MS - 1, 40, true), None);
        assert_eq!(sweep(LAND_MS, 40, true), Some(0));
        assert!(sweep(LAND_MS + SWEEP_MS - 1, 40, true).unwrap() < 40);
        assert_eq!(sweep(LAND_MS + SWEEP_MS, 40, true), None);
        assert_eq!(sweep(LAND_MS + 10, 40, false), None);
    }

    #[test]
    fn compact_numbers() {
        assert_eq!(compact(999), "999");
        assert_eq!(compact(1000), "1k");
        assert_eq!(compact(1234), "1.2k");
        assert_eq!(compact(12_345_678), "12.3M");
        assert_eq!(duration(Duration::from_secs(64)), "1m 04s");
    }
}
