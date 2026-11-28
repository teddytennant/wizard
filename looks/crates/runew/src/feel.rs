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
    ("Mana-gathering", "Mana-gathered"),
    ("Transfiguring", "Transfigured"),
    ("Bewitching", "Bewitched"),
    ("Beguiling", "Beguiled"),
    ("Ensorcelling", "Ensorcelled"),
    ("Glamouring", "Glamoured"),
    ("Mesmerizing", "Mesmerized"),
    ("Hallowing", "Hallowed"),
    ("Consecrating", "Consecrated"),
    ("Anointing", "Anointed"),
    ("Exorcising", "Exorcised"),
    ("Banishing", "Banished"),
    ("Binding", "Bound"),
    ("Unbinding", "Unbound"),
    ("Sealing", "Sealed"),
    ("Unsealing", "Unsealed"),
    ("Weaving", "Woven"),
    ("Unweaving", "Unwoven"),
    ("Stargazing", "Stargazed"),
    ("Moonwatching", "Moonwatched"),
    ("Comet-chasing", "Comet-chased"),
    ("Orb-polishing", "Orb-polished"),
    ("Tea-leaf-reading", "Tea-leaf-read"),
    ("Rune-reading", "Rune-read"),
    ("Bone-casting", "Bone-cast"),
    ("Tarot-shuffling", "Tarot-shuffled"),
    ("Palm-reading", "Palm-read"),
    ("Dowsing", "Dowsed"),
    ("Geomancing", "Geomanced"),
    ("Pyromancing", "Pyromanced"),
    ("Hydromancing", "Hydromanced"),
    ("Aeromancing", "Aeromanced"),
    ("Chronomancing", "Chronomanced"),
    ("Cartomancing", "Cartomanced"),
    ("Oneiromancing", "Oneiromanced"),
    ("Cauldron-stirring", "Cauldron-stirred"),
    ("Potion-mixing", "Potion-mixed"),
    ("Philter-making", "Philter-made"),
    ("Tincturing", "Tinctured"),
    ("Decocting", "Decocted"),
    ("Macerating", "Macerated"),
    ("Calcining", "Calcined"),
    ("Sublimating", "Sublimated"),
    ("Fermenting", "Fermented"),
    ("Precipitating", "Precipitated"),
    ("Crystallizing", "Crystallized"),
    ("Annealing", "Annealed"),
    ("Tempering", "Tempered"),
    ("Smelting", "Smelted"),
    ("Gilding", "Gilded"),
    ("Etching", "Etched"),
    ("Engraving", "Engraved"),
    ("Illuminating", "Illuminated"),
    ("Rubricating", "Rubricated"),
    ("Gold-leafing", "Gold-leafed"),
    ("Quill-sharpening", "Quill-sharpened"),
    ("Scroll-unfurling", "Scroll-unfurled"),
    ("Tome-thumbing", "Tome-thumbed"),
    ("Codex-consulting", "Codex-consulted"),
    ("Footnoting", "Footnoted"),
    ("Annotating", "Annotated"),
    ("Cross-referencing", "Cross-referenced"),
    ("Transcribing", "Transcribed"),
    ("Ciphering", "Ciphered"),
    ("Hedge-walking", "Hedge-walked"),
    ("Ley-line-tracing", "Ley-line-traced"),
    ("Stone-circling", "Stone-circled"),
    ("Fae-bargaining", "Fae-bargained"),
    ("Familiar-feeding", "Familiar-fed"),
    ("Raven-sending", "Raven-sent"),
    ("Cat-consulting", "Cat-consulted"),
    ("Toad-kissing", "Toad-kissed"),
    ("Broom-sweeping", "Broom-swept"),
    ("Beard-stroking", "Beard-stroked"),
    ("Robe-swishing", "Robe-swished"),
    ("Staff-tapping", "Staff-tapped"),
    ("Wand-polishing", "Wand-polished"),
    ("Candle-lighting", "Candle-lit"),
    ("Incense-burning", "Incense-burned"),
    ("Salt-circling", "Salt-circled"),
    ("Chalk-drawing", "Chalk-drawn"),
    ("Mirror-gazing", "Mirror-gazed"),
    ("Orb-gazing", "Orb-gazed"),
    ("Spirit-whispering", "Spirit-whispered"),
    ("Ghost-hushing", "Ghost-hushed"),
    ("Wisp-following", "Wisp-followed"),
    ("Lantern-swinging", "Lantern-swung"),
    ("Star-charting", "Star-charted"),
    ("Horoscoping", "Horoscoped"),
    ("Sextant-squinting", "Sextant-squinted"),
    ("Planet-aligning", "Planet-aligned"),
    ("Aether-tapping", "Aether-tapped"),
    ("Void-peering", "Void-peered"),
    ("Rift-mending", "Rift-mended"),
    ("Portal-opening", "Portal-opened"),
    ("Ward-mending", "Ward-mended"),
    ("Glyph-carving", "Glyph-carved"),
    ("Spell-checking", "Spell-checked"),
    ("Cantrip-casting", "Cantrip-cast"),
    ("Incanting", "Incanted"),
    ("Chanting", "Chanted"),
    ("Murmuring", "Murmured"),
    ("Intoning", "Intoned"),
    ("Rhyming", "Rhymed"),
    ("Riddling", "Riddled"),
    ("Lock-picking", "Lock-picked"),
    ("Key-forging", "Key-forged"),
    ("Map-unfolding", "Map-unfolded"),
    ("Compass-reading", "Compass-read"),
    ("Trail-blazing", "Trail-blazed"),
    ("Dragon-taming", "Dragon-tamed"),
    ("Griffin-saddling", "Griffin-saddled"),
    ("Phoenix-rekindling", "Phoenix-rekindled"),
    ("Unicorn-grooming", "Unicorn-groomed"),
    ("Gnome-negotiating", "Gnome-negotiated"),
    ("Troll-bribing", "Troll-bribed"),
    ("Goblin-haggling", "Goblin-haggled"),
    ("Dwarf-bargaining", "Dwarf-bargained"),
    ("Elf-consulting", "Elf-consulted"),
    ("Sprite-herding", "Sprite-herded"),
    ("Pixie-dusting", "Pixie-dusted"),
    ("Imp-wrangling", "Imp-wrangled"),
    ("Golem-animating", "Golem-animated"),
    ("Gargoyle-waking", "Gargoyle-woken"),
    ("Sphinx-riddling", "Sphinx-riddled"),
    ("Oracle-consulting", "Oracle-consulted"),
    ("Muse-summoning", "Muse-summoned"),
    ("Genie-bottling", "Genie-bottled"),
    ("Wish-granting", "Wish-granted"),
    ("Lamp-rubbing", "Lamp-rubbed"),
    ("Coin-flipping", "Coin-flipped"),
    ("Dice-rolling", "Dice-rolled"),
    ("Fortune-telling", "Fortune-told"),
    ("Omen-reading", "Omen-read"),
    ("Portent-weighing", "Portent-weighed"),
    ("Prophesying", "Prophesied"),
    ("Foreseeing", "Foreseen"),
    ("Foretelling", "Foretold"),
    ("Presaging", "Presaged"),
    ("Vaticinating", "Vaticinated"),
    ("Soothsaying", "Soothsaid"),
    ("Thaumaturging", "Thaumaturged"),
    ("Prestidigitating", "Prestidigitated"),
    ("Card-fanning", "Card-fanned"),
    ("Rabbit-hatting", "Rabbit-hatted"),
    ("Levitating", "Levitated"),
    ("Teleporting", "Teleported"),
    ("Blinking", "Blinked"),
    ("Shapeshifting", "Shapeshifted"),
    ("Polymorphing", "Polymorphed"),
    ("Shrinking", "Shrunk"),
    ("Enlarging", "Enlarged"),
    ("Hasting", "Hasted"),
    ("Time-turning", "Time-turned"),
    ("Hourglass-flipping", "Hourglass-flipped"),
    ("Sand-sifting", "Sand-sifted"),
    ("Stardust-sifting", "Stardust-sifted"),
    ("Moonbeam-bottling", "Moonbeam-bottled"),
    ("Lightning-catching", "Lightning-caught"),
    ("Thunder-taming", "Thunder-tamed"),
    ("Rain-calling", "Rain-called"),
    ("Wind-whistling", "Wind-whistled"),
    ("Frost-weaving", "Frost-woven"),
    ("Ember-tending", "Ember-tended"),
    ("Hearth-keeping", "Hearth-kept"),
    ("Herb-gathering", "Herb-gathered"),
    ("Mandrake-pulling", "Mandrake-pulled"),
    ("Moss-reading", "Moss-read"),
    ("Bark-whispering", "Bark-whispered"),
    ("Seed-blessing", "Seed-blessed"),
    ("Bloom-coaxing", "Bloom-coaxed"),
    ("Honey-charming", "Honey-charmed"),
    ("Wyrm-soothing", "Wyrm-soothed"),
    ("Kelpie-calming", "Kelpie-calmed"),
    ("Basilisk-dodging", "Basilisk-dodged"),
    ("Hydra-trimming", "Hydra-trimmed"),
    ("Cockatrice-shooing", "Cockatrice-shooed"),
    ("Spellbook-dusting", "Spellbook-dusted"),
    ("Mortar-grinding", "Mortar-ground"),
    ("Pestle-pounding", "Pestle-pounded"),
    ("Vial-corking", "Vial-corked"),
    ("Flask-swirling", "Flask-swirled"),
    ("Retort-heating", "Retort-heated"),
    ("Athanor-stoking", "Athanor-stoked"),
    ("Quicksilver-taming", "Quicksilver-tamed"),
    ("Lead-gilding", "Lead-gilded"),
    ("Wax-sealing", "Wax-sealed"),
    ("Starlight-spinning", "Starlight-spun"),
    ("Dream-catching", "Dream-caught"),
    ("Moon-bathing", "Moon-bathed"),
    ("Twilight-brewing", "Twilight-brewed"),
    ("Riddle-weaving", "Riddle-woven"),
    ("Cloak-folding", "Cloak-folded"),
    ("Familiar-scratching", "Familiar-scratched"),
    ("Owl-hooting", "Owl-hooted"),
    ("Bat-whistling", "Bat-whistled"),
    ("Spider-silking", "Spider-silked"),
    ("Will-o-wisping", "Will-o-wisped"),
    ("Fairy-ringing", "Fairy-ringed"),
    ("Sigil-sketching", "Sigil-sketched"),
    ("Hex-unknotting", "Hex-unknotted"),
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

/// The three reels of a turn: did it change files, did its commands pass, and did it finish
/// quicker than your turns usually take (a miss when it did not finish at all). The third one
/// is what moves on a turn that only talks.
pub fn reels(
    edits: usize,
    runs: usize,
    failed_runs: usize,
    finished: bool,
    quick: bool,
) -> [Reel; 3] {
    let changed = if edits > 0 { Reel::Hit } else { Reel::Blank };
    let ran = match (runs, failed_runs) {
        (0, _) => Reel::Blank,
        (_, 0) => Reel::Hit,
        _ => Reel::Miss,
    };
    let done = match (finished, quick) {
        (false, _) => Reel::Miss,
        (true, true) => Reel::Hit,
        (true, false) => Reel::Blank,
    };
    [changed, ran, done]
}

/// Whether a turn that took `secs` was quicker than usual: under the median of the recent
/// turns once there are a few, under twenty seconds before that.
pub fn quick(secs: f64, recent: &[f64]) -> bool {
    if recent.len() < 5 {
        return secs < 20.0;
    }
    let mut v = recent.to_vec();
    v.sort_by(f64::total_cmp);
    secs <= v[v.len() / 2]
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

    #[test]
    fn a_verb_does_not_come_back_while_it_is_recent() {
        let recent: Vec<usize> = (0..VERBS.len() - 1).collect();
        assert_eq!(pick_verb(7, &recent), VERBS.len() - 1);
    }

    #[test]
    fn every_verb_reads_as_a_word() {
        assert!(VERBS.len() >= 200, "{}", VERBS.len());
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
    fn reels_encode_the_outcome() {
        assert!(jackpot(&reels(2, 3, 0, true, true)));
        assert_eq!(
            reels(0, 1, 1, true, true),
            [Reel::Blank, Reel::Miss, Reel::Hit]
        );
        assert_eq!(reels(0, 0, 0, true, false)[2], Reel::Blank);
        assert_eq!(reels(0, 0, 0, false, true)[2], Reel::Miss);
        assert!(quick(3.0, &[]) && !quick(30.0, &[]));
        assert!(quick(4.0, &[1.0, 5.0, 6.0, 7.0, 8.0]) && !quick(7.5, &[1.0, 5.0, 6.0, 7.0, 8.0]));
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
