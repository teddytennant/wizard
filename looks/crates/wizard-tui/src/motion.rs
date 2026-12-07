//! How a running turn moves, and what it says it is doing.
//!
//! Both follow what wizard last sent, so they can be read: the moon turns quickly while the
//! model writes and slower while a tool runs, rocks while it thinks, and while nothing comes it
//! rocks ever slower and fades. A gap between two pieces of one thought is not a change. Every
//! time here is in milliseconds since the turn began, and nothing reads a clock.

use crate::feel::REEL;

/// What the model is doing, as far as can be told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// Nothing has come yet, and not for long.
    Starting,
    Writing,
    Thinking,
    Tool,
    /// Nothing has come for a while. It may be writing a call, thinking out of sight, or stuck.
    Waiting,
}

/// How long nothing can come before it is waiting. Thoughts come in bursts.
const QUIET: u64 = 3_000;
const QUIET_THINKING: u64 = 10_000;
/// A clock shorter than this says nothing, and nor does one this close to the turn's.
const COUNTED: u64 = 5_000;
/// How long `thought for` stays, and how long a thought has to be to have one.
const BEAT: u64 = 2_500;
const THOUGHT: u64 = 3_000;
/// How long the pace takes to get to a new one, about.
const EASE: f64 = 600.0;

/// How far the light of a sweep reaches on each side, in columns.
pub const REACH: f64 = 3.5;

#[derive(Clone, Debug)]
pub struct Motion {
    /// What came last, and when.
    last: Work,
    heard: u64,
    /// The first and the last piece of the thought that is going on.
    thought: Option<(u64, u64)>,
    /// When a thought ended, and how long it was.
    ended: Option<(u64, u64)>,
    /// Where the moon is, in quarters, the time of one now, and when that was.
    phase: f64,
    pace: f64,
    at: u64,
    /// The sweep along the word: when it began and the time of one column. Then when the next
    /// one may begin.
    sweep: Option<(u64, u64)>,
    rest: u64,
}

impl Motion {
    pub fn new(now: u64) -> Motion {
        Motion {
            last: Work::Starting,
            heard: now,
            thought: None,
            ended: None,
            phase: 0.0,
            pace: 180.0,
            at: now,
            sweep: None,
            rest: now,
        }
    }

    pub fn wrote(&mut self, now: u64) {
        self.end_thought(now);
        (self.last, self.heard) = (Work::Writing, now);
    }

    pub fn thought(&mut self, now: u64) {
        let first = self.thought.map_or(now, |(first, _)| first);
        self.thought = Some((first, now));
        (self.last, self.heard) = (Work::Thinking, now);
    }

    /// A call began, printed something or ended.
    pub fn tool(&mut self, now: u64) {
        self.end_thought(now);
        (self.last, self.heard) = (Work::Tool, now);
    }

    /// It goes on after waiting for the user, whose time is not the model's.
    pub fn resume(&mut self, now: u64) {
        (self.last, self.heard) = (Work::Starting, now);
    }

    /// A thought goes on until something else comes, or until it is waiting: past that it
    /// cannot be told from silence. The clock that runs and the one it ends with are the same.
    fn thought_for(&self, now: u64) -> Option<u64> {
        let (first, last) = self.thought?;
        Some(now.min(last + QUIET_THINKING).saturating_sub(first))
    }

    fn end_thought(&mut self, now: u64) {
        if let Some(took) = self.thought_for(now) {
            if took >= THOUGHT {
                self.ended = Some((now, took));
            }
        }
        self.thought = None;
    }

    /// How long nothing has come.
    fn quiet(&self, now: u64) -> u64 {
        now.saturating_sub(self.heard)
    }

    /// `tools`: some are running.
    pub fn work(&self, now: u64, tools: bool) -> Work {
        let quiet = self.quiet(now);
        match self.last {
            _ if tools => Work::Tool,
            Work::Thinking if quiet < QUIET_THINKING => Work::Thinking,
            Work::Thinking => Work::Waiting,
            _ if quiet >= QUIET => Work::Waiting,
            last => last,
        }
    }

    /// What it is doing, in words, for a row that begins with how long the turn has gone on.
    /// Empty when that says nothing new: text that is being written is on screen, and so is
    /// a call that runs. `away`: they are scrolled out of sight.
    pub fn label(&self, now: u64, tools: bool, away: bool) -> String {
        let timed = |what: &str, ms: u64| match beside(ms, now) {
            Some(t) => format!("{what} {t}"),
            None => what.to_string(),
        };
        match self.work(now, tools) {
            Work::Thinking => {
                return timed("thinking", self.thought_for(now).unwrap_or(0));
            }
            Work::Waiting => return timed("waiting for the model", self.quiet(now)),
            _ => {}
        }
        match self.ended {
            Some((at, took)) if now.saturating_sub(at) < BEAT => {
                format!("thought for {}", secs(took))
            }
            _ if away && self.work(now, tools) == Work::Writing => "writing".into(),
            _ => String::new(),
        }
    }

    /// Move on to `now`. Called each frame, however far apart they are.
    pub fn step(&mut self, now: u64, tools: bool) {
        // a frame that was long in coming (a stopped job) does not make the moon jump
        let passed = now.saturating_sub(self.at).min(250) as f64;
        self.at = now;
        let want = match self.work(now, tools) {
            Work::Writing => 160.0,
            Work::Starting => 180.0,
            Work::Tool => 240.0,
            Work::Thinking => 340.0,
            Work::Waiting => 340.0 + 640.0 * self.silence(now),
        };
        self.pace += (want - self.pace) * (passed / EASE).min(1.0);
        self.phase = (self.phase + passed / self.pace) % REEL.len() as f64;
    }

    /// How far into a long silence it is: 0 to 1, at half a minute.
    fn silence(&self, now: u64) -> f64 {
        self.quiet(now).min(30_000) as f64 / 30_000.0
    }

    /// The moon.
    pub fn face(&self, now: u64, tools: bool, reduced: bool) -> &'static str {
        if reduced {
            return REEL[0];
        }
        // it rests at either end and is quickly through what is between them
        let i = match self.phase / REEL.len() as f64 {
            p if p < 0.36 => 0,
            p if p < 0.5 => 1,
            p if p < 0.86 => 2,
            _ => 3,
        };
        match self.work(now, tools) {
            Work::Thinking | Work::Waiting => REEL[[0, 1, 2, 1][i]],
            _ => REEL[i],
        }
    }

    /// How faded the moon is: not, some, or a lot.
    pub fn faded(&self, now: u64, tools: bool) -> u8 {
        match (self.work(now, tools), self.quiet(now)) {
            (Work::Waiting, 20_000..) => 2,
            (Work::Waiting, 10_000..) => 1,
            _ => 0,
        }
    }

    /// The light on the moon: most while it rests at an end, and least on its way to the other,
    /// so that between two faces it is never still.
    pub fn light(&self, reduced: bool) -> f64 {
        if reduced {
            return 0.0;
        }
        // the ends are at 0.18 and 0.68 of a turn
        let p = self.phase / REEL.len() as f64 - 0.18;
        0.5 + 0.5 * (p * 2.0 * std::f64::consts::TAU).cos()
    }

    /// Something glides, so frames come faster.
    pub fn glides(&self, now: u64, tools: bool) -> bool {
        self.sweep.is_some() || self.work(now, tools) != Work::Waiting
    }

    /// Where the middle of the sweep along a word of `len` columns is. It comes from before the
    /// word and goes on past its end, always at the same speed, and once begun it gets there.
    pub fn band(&mut self, now: u64, tools: bool, len: usize, reduced: bool) -> Option<f64> {
        if reduced || len == 0 {
            return None;
        }
        let cols = len as f64 + 2.0 * REACH;
        if let Some((began, col)) = self.sweep {
            let at = now.saturating_sub(began) as f64 / col as f64;
            if at < cols {
                return Some(at - REACH);
            }
            self.sweep = None;
            self.rest = now + (cols * col as f64) as u64;
        }
        let col = match self.work(now, tools) {
            Work::Waiting => return None,
            Work::Thinking | Work::Tool => 80,
            _ => 40,
        };
        if now >= self.rest {
            self.sweep = Some((now, col));
            return Some(-REACH);
        }
        None
    }
}

fn secs(ms: u64) -> String {
    crate::feel::duration(std::time::Duration::from_secs(ms / 1000))
}

/// A second clock beside the turn's, when it says something that one does not.
pub fn beside(ms: u64, turn: u64) -> Option<String> {
    (ms >= COUNTED && turn.saturating_sub(ms) >= COUNTED).then(|| secs(ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: u64 = 40;

    /// Every frame from `from` to `to`: its label, face and band.
    fn play(m: &mut Motion, from: u64, to: u64) -> Vec<(u64, String, &'static str, Option<f64>)> {
        (from..to)
            .step_by(FRAME as usize)
            .map(|now| {
                m.step(now, false);
                let band = m.band(now, false, 9, false);
                (
                    now,
                    m.label(now, false, true),
                    m.face(now, false, false),
                    band,
                )
            })
            .collect()
    }

    /// Labels without their clocks, each time one changes.
    fn changes(frames: &[(u64, String, &'static str, Option<f64>)]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (_, label, ..) in frames {
            let what = label.trim_end_matches(|c: char| c.is_ascii_digit() || " ms".contains(c));
            if out.last().is_none_or(|l| l != what) {
                out.push(what.to_string());
            }
        }
        out
    }

    /// How many times the face changes in a second, over three.
    fn turns(m: &mut Motion, from: u64) -> usize {
        let frames = play(m, from, from + 3_000);
        frames.windows(2).filter(|w| w[0].2 != w[1].2).count() / 3
    }

    #[test]
    fn bursts_of_one_thought_are_one_label_and_it_ends() {
        // well into a turn, so that its clock is not the turn's, and shows
        let from = 60_000;
        let mut m = Motion::new(from);
        let mut frames = Vec::new();
        let bursts = [0, 2_500, 6_900, 9_200, 13_700, 18_200, 22_000, 28_000];
        for (i, at) in bursts.iter().enumerate() {
            m.thought(from + at);
            let next = bursts.get(i + 1).copied().unwrap_or(29_000);
            frames.extend(play(&mut m, from + at, from + next));
        }
        assert_eq!(changes(&frames), ["thinking"]);
        // the clock is of the whole thought, and never goes back
        let clock = |l: &str| -> u64 {
            let t = l
                .trim_start_matches("thinking")
                .trim()
                .trim_end_matches('s');
            t.parse().unwrap_or(0)
        };
        let clocks: Vec<u64> = frames.iter().map(|f| clock(&f.1)).collect();
        assert!(
            clocks.is_sorted() && clocks.last() == Some(&28),
            "{clocks:?}"
        );
        assert_eq!(m.label(from + 29_000, false, true), "thinking 29s");
        m.wrote(from + 29_000);
        let after = play(&mut m, from + 29_000, from + 31_900);
        assert_eq!(changes(&after), ["thought for", "writing"]);
        // as long as the clock got to, not less
        assert_eq!(after[0].1, "thought for 29s");
        // a short one is not worth a word
        let mut m = Motion::new(0);
        m.thought(0);
        m.thought(1_000);
        m.wrote(1_200);
        assert_eq!(m.label(1_300, false, true), "writing");
    }

    #[test]
    fn a_thought_never_ends_shorter_than_it_was_said_to_be() {
        let from = 60_000;
        for quiet in [0, 1_500, 5_000, 9_900, 12_000, 40_000] {
            let mut m = Motion::new(from);
            m.thought(from);
            m.thought(from + 10_000);
            let end = from + 10_000 + quiet;
            let secs = |l: &str| {
                l.rsplit(' ')
                    .next()
                    .unwrap()
                    .trim_end_matches('s')
                    .parse()
                    .ok()
            };
            let shown = play(&mut m, from, end + FRAME);
            let shown = shown.iter().filter(|f| f.1.starts_with("thinking"));
            let most: Option<u64> = shown.filter_map(|f| secs(&f.1)).max();
            m.wrote(end);
            let ended: Option<u64> = secs(&m.label(end, false, false));
            assert!(
                ended >= most && ended <= Some(20),
                "{most:?} then {ended:?}, quiet {quiet}"
            );
        }
    }

    #[test]
    fn a_sweep_always_gets_to_the_end_of_the_word() {
        let mut m = Motion::new(0);
        m.wrote(0);
        let mut frames = play(&mut m, 0, 2_000);
        m.wrote(2_000);
        frames.extend(play(&mut m, 2_000, 30_000));
        let bands: Vec<Option<f64>> = frames.iter().map(|f| f.3).collect();
        let mut ends = 0;
        for w in bands.windows(2) {
            if let (Some(a), None) = (w[0], w[1]) {
                assert!(a >= 8.0, "it stopped at {a} of 9");
                ends += 1;
            }
            if let (Some(a), Some(b)) = (w[0], w[1]) {
                // never two columns at once, and never still: nothing sticks or is skipped
                assert!(b > a && b - a <= 1.01, "from {a} to {b}");
            }
        }
        assert!(ends >= 2, "{ends} sweeps");
        // and none begins in a silence
        let late = frames.iter().filter(|f| f.0 > 7_000);
        assert!(late.clone().all(|f| f.3.is_none()));
    }

    #[test]
    fn the_pace_says_what_it_is_doing_and_slows_in_a_silence() {
        let mut m = Motion::new(0);
        let busy = |f: fn(&mut Motion, u64)| {
            let mut m = Motion::new(0);
            for t in (0..4_000).step_by(400) {
                f(&mut m, t);
                play(&mut m, t, t + 400);
            }
            f(&mut m, 4_000);
            turns(&mut m, 4_000)
        };
        let writing = busy(Motion::wrote);
        let thinking = busy(Motion::thought);
        assert!(writing >= thinking * 2, "{writing} and {thinking}");
        m.wrote(0);
        play(&mut m, 0, 5_000);
        let early = turns(&mut m, 5_000);
        play(&mut m, 8_000, 31_000);
        let late = turns(&mut m, 31_000);
        assert!(writing > early && early > late, "{writing} {early} {late}");
        assert_eq!((m.faded(5_000, false), m.faded(12_000, false)), (0, 1));
        assert_eq!(m.faded(25_000, false), 2);
        // the turn's clock says as much, so this has none
        assert_eq!(m.label(34_000, false, true), "waiting for the model");
        // a tool that says nothing is still a tool that runs
        assert_eq!(
            (m.work(34_000, true), m.faded(34_000, true)),
            (Work::Tool, 0)
        );
    }

    #[test]
    fn a_change_of_pace_is_gradual() {
        let mut m = Motion::new(0);
        m.wrote(0);
        let mut last = m.pace;
        for now in (0..40_000).step_by(FRAME as usize) {
            if now == 20_000 {
                m.wrote(now);
            }
            m.step(now, false);
            assert!(
                (m.pace - last).abs() <= 120.0,
                "{last} to {} at {now}",
                m.pace
            );
            last = m.pace;
        }
        // and a frame that was long in coming moves it no further than a few quarters
        let before = m.phase;
        m.step(900_000, false);
        let moved = (m.phase - before).rem_euclid(REEL.len() as f64);
        assert!(moved < 3.0, "{moved}");
    }

    #[test]
    fn the_moon_rests_at_its_ends_and_its_light_never_jumps() {
        let mut m = Motion::new(0);
        let (mut holds, mut face, mut held) = (Vec::new(), "", 0);
        let mut light = m.light(false);
        for now in (0..6_000).step_by(FRAME as usize) {
            m.wrote(now);
            m.step(now, false);
            assert!((m.light(false) - light).abs() < 0.45, "at {now}");
            light = m.light(false);
            let shown = m.face(now, false, false);
            if shown == face {
                held += FRAME;
            } else {
                holds.push((face, held));
                (face, held) = (shown, FRAME);
            }
        }
        let of = |i: usize| -> Vec<u64> {
            let steady = holds.iter().skip(6).filter(|h| h.0 == REEL[i]);
            steady.map(|h| h.1).collect()
        };
        for (end, between) in [(0, 1), (2, 3)] {
            let (rests, passes) = (of(end), of(between));
            assert!(rests.iter().min() >= Some(&200), "{rests:?}");
            assert!(passes.iter().max() <= Some(&120), "{passes:?}");
        }
        assert_eq!(m.light(true), 0.0);
    }

    #[test]
    fn rocking_goes_back() {
        let mut m = Motion::new(0);
        m.thought(0);
        let faces: Vec<&str> = play(&mut m, 0, 6_000).iter().map(|f| f.2).collect();
        assert!(
            !faces.contains(&REEL[3]),
            "it rocks, and does not turn over"
        );
    }

    #[test]
    fn a_row_says_nothing_twice() {
        // the same time as the turn's is not said again
        let mut m = Motion::new(0);
        assert_eq!(m.label(6_000, false, false), "waiting for the model");
        m.wrote(30_000);
        assert_eq!(m.label(38_000, false, false), "waiting for the model 8s");
        // text can be seen being written, unless it is out of sight
        assert_eq!(m.label(31_000, false, false), "");
        assert_eq!(m.label(31_000, false, true), "writing");
        assert_eq!(beside(12_000, 14_000), None);
        assert_eq!(beside(12_000, 60_000).as_deref(), Some("12s"));
        assert_eq!(beside(2_000, 60_000), None);
    }

    #[test]
    fn reduced_motion_is_at_rest_and_still_says_what_goes_on() {
        let mut m = Motion::new(20_000);
        m.thought(20_000);
        for now in (20_000..29_000).step_by(FRAME as usize) {
            m.step(now, false);
            assert_eq!(m.face(now, false, true), REEL[0]);
            assert_eq!(m.band(now, false, 9, true), None);
        }
        assert_eq!(m.label(28_000, false, true), "thinking 8s");
    }
}
