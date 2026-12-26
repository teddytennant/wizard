//! Motion: the reel that spins while a turn runs, the counters that roll, and the payout line
//! that lands when it ends.
//!
//! Everything here is a pure function of elapsed milliseconds and a seed, so it draws the same
//! frame in a test as on screen, and nothing ever waits for an animation: input, output and
//! the next prompt go through whatever frame happens to be showing. Reduced motion shows each
//! thing's resting state.

use std::time::Duration;

/// One frame is about this long while something runs, for its clock and its counter.
pub const TICK: Duration = Duration::from_millis(80);
/// And this long while something glides.
pub const GLIDE: Duration = Duration::from_millis(40);

/// How much light falls `away` columns from the middle of a glow that reaches `half` columns.
/// It fades out to nothing at its edge, so what moves through it has no hard edge either.
pub fn falloff(away: f64, half: f64) -> f64 {
    let x = (away.abs() / half).min(1.0);
    (x * std::f64::consts::FRAC_PI_2).cos().powi(2)
}

/// The words a turn rolls. Present for the running line, past for the payout. A turn rolls one
/// when it starts and keeps it.
pub const VERBS: &[(&str, &str)] = &[
    ("Scrying", "Scried"),
    ("Divining", "Divined"),
    ("Charming", "Charmed"),
    ("Hexing", "Hexed"),
    ("Warding", "Warded"),
    ("Kindling", "Kindled"),
    ("Steeping", "Steeped"),
    ("Infusing", "Infused"),
    ("Enchanting", "Enchanted"),
    ("Bewitching", "Bewitched"),
    ("Beguiling", "Beguiled"),
    ("Mesmerizing", "Mesmerized"),
    ("Spellcasting", "Spellcast"),
    ("Runecasting", "Runecast"),
    ("Stargazing", "Stargazed"),
    ("Moongazing", "Moongazed"),
    ("Dowsing", "Dowsed"),
    ("Auguring", "Augured"),
    ("Prophesying", "Prophesied"),
    ("Levitating", "Levitated"),
    ("Hallowing", "Hallowed"),
    ("Smoldering", "Smoldered"),
    ("Glimmering", "Glimmered"),
    ("Gleaming", "Gleamed"),
    ("Sparkling", "Sparkled"),
    ("Twinkling", "Twinkled"),
    ("Flickering", "Flickered"),
    ("Shimmering", "Shimmered"),
    ("Glowing", "Glowed"),
    ("Thrumming", "Thrummed"),
    ("Humming", "Hummed"),
    ("Chanting", "Chanted"),
    ("Murmuring", "Murmured"),
    ("Whispering", "Whispered"),
    ("Intoning", "Intoned"),
    ("Incanting", "Incanted"),
    ("Rhyming", "Rhymed"),
    ("Riddling", "Riddled"),
    ("Alchemizing", "Alchemized"),
    ("Conjuring", "Conjured"),
    ("Daydreaming", "Daydreamed"),
    ("Musing", "Mused"),
    ("Mulling", "Mulled"),
    ("Wandering", "Wandered"),
    ("Drifting", "Drifted"),
    ("Hovering", "Hovered"),
    ("Orbiting", "Orbited"),
    ("Swirling", "Swirled"),
    ("Beckoning", "Beckoned"),
    ("Wishing", "Wished"),
    ("Dreaming", "Dreamed"),
    ("Stirring", "Stirred"),
    ("Simmering", "Simmered"),
    ("Bubbling", "Bubbled"),
    ("Crackling", "Crackled"),
    ("Sizzling", "Sizzled"),
    ("Fizzing", "Fizzed"),
    ("Flaring", "Flared"),
    ("Waxing", "Waxed"),
    ("Waning", "Waned"),
    ("Wafting", "Wafted"),
    ("Billowing", "Billowed"),
    ("Shapeshifting", "Shapeshifted"),
    ("Meditating", "Meditated"),
    ("Communing", "Communed"),
    ("Entrancing", "Entranced"),
    ("Bedazzling", "Bedazzled"),
    ("Dazzling", "Dazzled"),
    ("Wandwaving", "Wandwaved"),
    ("Candlegazing", "Candlegazed"),
    ("Cloudgazing", "Cloudgazed"),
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

/// The local time now as `3:42 PM`, or empty when it cannot be read.
pub fn clock_now() -> String {
    #[cfg(windows)]
    let (hour, min) = agent_core::win::local_time();
    #[cfg(unix)]
    let Some((hour, min)) = local_time() else {
        return String::new();
    };
    clock(hour, min)
}

#[cfg(unix)]
fn local_time() -> Option<(u32, u32)> {
    // SAFETY: time(NULL) and localtime_r into a zeroed tm we own
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        tm
    };
    Some((tm.tm_hour as u32, tm.tm_min as u32))
}

/// `hour` (0 to 23) and `min` as a twelve hour clock.
pub fn clock(hour: u32, min: u32) -> String {
    let h = match hour % 12 {
        0 => 12,
        h => h,
    };
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("{h}:{min:02} {half}")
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
pub const SWEEP_MS: u64 = 900;

/// How long what a good turn lands on takes to settle from its brightest.
pub const BLOOM_MS: u64 = 700;

/// When a payout is done moving: a jackpot also waits for its sweep.
pub fn payout_ms(jackpot: bool) -> u64 {
    if jackpot {
        LAND_MS + SWEEP_MS + 60
    } else {
        LAND_MS + BLOOM_MS
    }
}

/// The light on what a good turn landed on, `ms` after it ended: all of it while the glyph
/// turns and as it lands, then less and less.
pub fn bloom(ms: u64, reduced: bool) -> f64 {
    if reduced {
        return 0.0;
    }
    let left = 1.0 - ms.saturating_sub(LAND_MS) as f64 / BLOOM_MS as f64;
    left.clamp(0.0, 1.0).powi(2)
}

/// How far a jackpot's sweep reaches on each side of its middle, for a line this wide. It is
/// wider than the middle moves in two frames, so no column is left out even when one is late.
pub fn reach(width: usize) -> f64 {
    (width as f64 / 5.0).max(6.0)
}

/// Where the middle of a jackpot's sweep is, in columns, `ms` after the turn ended, or `None`
/// when there is no sweep or it is over. It sets off and arrives slowly, out of sight.
pub fn sweep(ms: u64, width: usize, on: bool) -> Option<f64> {
    if !on || !(LAND_MS..LAND_MS + SWEEP_MS).contains(&ms) || width == 0 {
        return None;
    }
    let t = (ms - LAND_MS) as f64 / SWEEP_MS as f64;
    let eased = t * t * (3.0 - 2.0 * t);
    let reach = reach(width);
    Some(eased * (width as f64 + 2.0 * reach) - reach)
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

    /// With what is remembered of it, a word used lately does not come back, and there is
    /// always one to pick.
    #[test]
    fn no_word_comes_back_for_most_of_the_list() {
        let mut feel = crate::app::FeelState::default();
        let mut last = std::collections::HashMap::new();
        for turn in 0..VERBS.len() * 5 {
            let verb = pick_verb(mix(turn as u64), &feel.recent_verbs);
            if let Some(before) = last.insert(verb, turn) {
                let gap = turn - before;
                assert!(gap * 2 > VERBS.len(), "{} after {gap} turns", VERBS[verb].0);
            }
            feel.record(verb);
        }
        assert!(
            last.len() * 10 > VERBS.len() * 9,
            "only {} are used",
            last.len()
        );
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
            VERBS.len() >= 60,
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
        assert!(VERBS.len() >= 60, "{}", VERBS.len());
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
        assert!(sweep(LAND_MS, 40, true).unwrap() < 0.0, "from out of sight");
        assert!(sweep(LAND_MS + SWEEP_MS - 1, 40, true).unwrap() > 40.0);
        assert_eq!(sweep(LAND_MS + SWEEP_MS, 40, true), None);
        assert_eq!(sweep(LAND_MS + 10, 40, false), None);
    }

    #[test]
    fn a_sweep_lights_every_column_even_when_frames_are_late() {
        for width in [12, 33, 60, 98, 198] {
            for frame in [40, 55, 80] {
                for first in [0, 7, 31] {
                    let mut best = vec![0.0f64; width];
                    let mut last = None;
                    for ms in (LAND_MS + first..LAND_MS + SWEEP_MS).step_by(frame) {
                        let at = sweep(ms, width, true).unwrap();
                        assert!(last.is_none_or(|l| at > l), "it only goes on");
                        last = Some(at);
                        for (col, b) in best.iter_mut().enumerate() {
                            *b = b.max(falloff(col as f64 - at, reach(width)));
                        }
                    }
                    // bright enough for a terminal with only two shades too
                    let dark = best.iter().position(|b| *b < 0.5);
                    assert_eq!(dark, None, "{width} wide, {frame}ms frames from {first}");
                }
            }
        }
    }

    #[test]
    fn a_good_turn_lands_brighter_than_it_rests_and_settles() {
        assert_eq!((bloom(0, false), bloom(LAND_MS, false)), (1.0, 1.0));
        let all: Vec<f64> = (LAND_MS..LAND_MS + BLOOM_MS + 40)
            .step_by(40)
            .map(|ms| bloom(ms, false))
            .collect();
        assert!(
            all.windows(2).all(|w| w[1] <= w[0] && w[0] - w[1] < 0.15),
            "{all:?}"
        );
        assert_eq!(bloom(payout_ms(false), false), 0.0);
        assert_eq!(bloom(0, true), 0.0);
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
