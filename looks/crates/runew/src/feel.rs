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
    ("Enchanting", "Enchanted"),
    ("Summoning", "Summoned"),
    ("Inscribing", "Inscribed"),
    ("Invoking", "Invoked"),
    ("Distilling", "Distilled"),
    ("Kindling", "Kindled"),
    ("Warding", "Warded"),
    ("Hexing", "Hexed"),
    ("Charming", "Charmed"),
    ("Auguring", "Augured"),
    ("Spellbinding", "Spellbound"),
    ("Alchemizing", "Alchemized"),
    ("Runecasting", "Runecast"),
    ("Sigil-tracing", "Sigil-traced"),
    ("Starreading", "Starread"),
    ("Wandwaving", "Wandwaved"),
    ("Grimoiring", "Grimoired"),
    ("Mana-gathering", "Mana-gathered"),
];

/// The symbols on a reel. `◆` is a hit, `✕` a miss, `·` nothing to report.
pub const REEL: &[&str] = &["◇", "◈", "◆", "✧", "◊", "✦"];

/// The running glyph: one reel cell turning over.
pub fn spinner(ms: u64, reduced: bool) -> &'static str {
    if reduced {
        return "◆";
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

/// The verb a turn landed on. Spins through others for the first moments of the turn, the
/// pull of the lever, then holds.
pub fn verb(seed: u64, ms: u64, reduced: bool) -> (&'static str, &'static str, bool) {
    let landed = VERBS[(mix(seed) % VERBS.len() as u64) as usize];
    const SPIN_MS: u64 = 420;
    if reduced || ms >= SPIN_MS {
        return (landed.0, landed.1, true);
    }
    let i = mix(seed ^ (ms / 60 + 1)) % VERBS.len() as u64;
    (VERBS[i as usize].0, VERBS[i as usize].1, false)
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

/// How a turn came out, one reel each. The three land left to right; three hits is the
/// jackpot. Each reel is a fact, so the line still says what happened with color off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reel {
    Hit,
    Miss,
    Blank,
}

impl Reel {
    pub fn glyph(self) -> &'static str {
        match self {
            Reel::Hit => "◆",
            Reel::Miss => "✕",
            Reel::Blank => "·",
        }
    }
}

/// The three reels of a turn: did it change files, did its commands pass, did it finish.
pub fn reels(edits: usize, runs: usize, failed_runs: usize, finished: bool) -> [Reel; 3] {
    let changed = if edits > 0 { Reel::Hit } else { Reel::Blank };
    let ran = match (runs, failed_runs) {
        (0, _) => Reel::Blank,
        (_, 0) => Reel::Hit,
        _ => Reel::Miss,
    };
    let done = if finished { Reel::Hit } else { Reel::Miss };
    [changed, ran, done]
}

pub fn jackpot(r: &[Reel; 3]) -> bool {
    r.iter().all(|x| *x == Reel::Hit)
}

/// When reel `i` of the payout stops, in ms after the turn ended.
pub fn reel_stop(i: usize) -> u64 {
    140 + 110 * i as u64
}

/// The payout has finished moving and can go into scrollback.
pub const PAYOUT_MS: u64 = 140 + 110 * 3 + 120;

/// How long a jackpot's sweep takes to run along the line.
pub const SWEEP_MS: u64 = 420;

/// When a payout is done moving: a jackpot also waits for its sweep.
pub fn payout_ms(jackpot: bool) -> u64 {
    if jackpot {
        reel_stop(2) + SWEEP_MS + 60
    } else {
        PAYOUT_MS
    }
}

/// The column, from the start of the facts, a jackpot's sweep is at `ms` after the turn
/// ended, or `None` when there is no sweep or it is over.
pub fn sweep(ms: u64, width: usize, on: bool) -> Option<usize> {
    let start = reel_stop(2);
    if !on || ms < start || ms >= start + SWEEP_MS || width == 0 {
        return None;
    }
    Some(((ms - start) * width as u64 / SWEEP_MS) as usize)
}

/// What reel `i` shows `ms` after the turn ended: a blur of symbols, then where it stopped.
pub fn reel_face(
    i: usize,
    landed: Reel,
    ms: u64,
    seed: u64,
    reduced: bool,
) -> (&'static str, bool) {
    if reduced || ms >= reel_stop(i) {
        return (landed.glyph(), true);
    }
    let k = mix(seed ^ (i as u64 * 7919) ^ (ms / 40)) % REEL.len() as u64;
    (REEL[k as usize], false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verb_holds_once_the_lever_settles() {
        let (a, past, held) = verb(42, 500, false);
        assert!(held);
        assert_eq!(verb(42, 5000, false).0, a);
        assert!(VERBS.iter().any(|(_, p)| *p == past));
        // reduced motion lands at once
        assert!(verb(42, 0, true).2);
    }

    #[test]
    fn every_verb_reads_as_a_word() {
        for (now, past) in VERBS {
            assert!(now.chars().next().unwrap().is_uppercase(), "{now}");
            assert!(
                now[1..].chars().all(|c| c.is_lowercase() || c == '-'),
                "{now}"
            );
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
    fn reels_encode_the_outcome() {
        assert!(jackpot(&reels(2, 3, 0, true)));
        assert_eq!(reels(0, 1, 1, true), [Reel::Blank, Reel::Miss, Reel::Hit]);
        assert_eq!(reels(0, 0, 0, false)[2], Reel::Miss);
    }

    #[test]
    fn a_sweep_runs_once_after_the_last_reel() {
        assert_eq!(sweep(reel_stop(2) - 1, 40, true), None);
        assert_eq!(sweep(reel_stop(2), 40, true), Some(0));
        assert!(sweep(reel_stop(2) + SWEEP_MS - 1, 40, true).unwrap() < 40);
        assert_eq!(sweep(reel_stop(2) + SWEEP_MS, 40, true), None);
        assert_eq!(sweep(reel_stop(2) + 10, 40, false), None);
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
