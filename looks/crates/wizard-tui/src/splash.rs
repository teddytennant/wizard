//! The wizard's hat, drawn in the empty transcript when a session opens.
//!
//! The same mark as the website: points on a brim and a cone with a bent tip, lit from the
//! upper left, put on a grid of cells and read off a ramp of glyphs. It condenses out of
//! scattered points while it turns to its place, in just over a second, then holds still and is
//! not redrawn. A resize draws the still again. It answers the pointer too: it turns and leans
//! toward it, parts under it, and a click sends a ring through it. When the pointer stops or
//! leaves it eases back to the still and asks for no more frames. The terminal is asked for the
//! pointer's every movement (mode 1003) only while the hat is there.
//!
//! None of it runs before the first frame. The first draw only notes that the TUI is up, the
//! next tick (a frame later) reads the setting and builds the points, and what is on screen
//! once it is done is made once. Time comes in as an argument, as in `motion`.

use std::path::Path;
use std::sync::Arc;

use crate::app::App;
use crate::style;
use crate::text::{span, Line, Span};

/// The size of the picture, in cells. A cell is about twice as tall as it is wide.
pub const W: usize = 52;
pub const H: usize = 14;
/// Columns to a unit of the hat's own size, and the row of it that is the middle of the picture.
const SCALE: f32 = 16.5;
const MIDDLE: f32 = 0.5;
/// How long it takes, in milliseconds: the last point is placed and the turn is done.
pub const DONE: u64 = 1_300;
/// How long one point takes to get where it goes, and the longest it waits to start.
/// The picture changes this often at most, in milliseconds.
const STEP: u64 = 33;
/// How long a pointer that has stopped counts, how long a click rings, and how far outside the
/// picture the pointer still leans it, in ms and cells.
const HOLD: u64 = 160;
const POKE: u64 = 900;
const NEAR: f32 = 8.0;
const SPRING: f32 = 0.95;
const WAIT: f32 = 0.3;
const POINTS: usize = 2_000;
const RAMP: [char; 11] = [' ', '.', '·', ':', '-', '=', '+', '*', '%', '#', '@'];
/// Where the hat ends up facing, how far it turns on the way, and how far it leans toward us.
const YAW: f32 = 0.1;
const TURN: f32 = 1.5;
const PITCH: f32 = 0.12;
/// Towards the light, from the viewer: up, left and in front.
const LIGHT: [f32; 3] = [-0.5, 0.58, 0.64];

#[derive(Clone, Copy)]
struct Point {
    at: [f32; 3],
    from: [f32; 3],
    normal: [f32; 3],
    amb: f32,
    lit: f32,
    wait: f32,
}

enum Phase {
    /// Nothing drawn yet.
    Fresh,
    /// The first frame is out; the next tick starts it.
    Starting,
    /// When it began, its points, and the last picture with the step of the time it is of.
    Playing(u64, Vec<Point>, Option<(u64, Arc<[Line]>)>),
    /// The picture, and the points to move again when the pointer comes. No points: reduced
    /// motion, and nothing answers the pointer.
    Still(Arc<[Line]>, Vec<Point>, Option<(u64, Arc<[Line]>)>),
    Gone,
}

/// What the pointer is doing to it, in the picture's own cells.
#[derive(Clone, Copy, Default)]
struct Touch {
    at: (f32, f32),
    /// How much it counts, 0 to 1: it rises while the pointer moves over the hat and falls
    /// back when it stops or leaves.
    strength: f32,
    inside: bool,
    /// When it last moved over the hat, and when the strength was last eased.
    moved: u64,
    eased: u64,
    /// A click: when, and where.
    poke: Option<(u64, f32, f32)>,
    /// Something is not at rest.
    live: bool,
}

/// `Touch` at a moment, for `paint`.
#[derive(Clone, Copy, Default)]
struct Fx {
    at: (f32, f32),
    strength: f32,
    poke: Option<(f32, f32, f32)>,
    clock: f32,
}

pub struct Splash {
    phase: Phase,
    touch: Touch,
    /// The terminal has been asked for every movement of the pointer.
    motion: bool,
}

impl Default for Splash {
    fn default() -> Splash {
        Splash {
            phase: Phase::Fresh,
            touch: Touch::default(),
            motion: false,
        }
    }
}

impl Splash {
    /// It will not show: a resumed session, or one that opens on a prompt.
    pub fn off(&mut self) {
        self.phase = Phase::Gone;
    }

    /// Something has to be drawn again soon: it is about to start, or it moves.
    pub fn moving(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Playing(..)) || self.touch.live
    }

    /// The pointer has something to do here: the hat is on screen and answers it.
    fn wants_motion(&self) -> bool {
        match &self.phase {
            Phase::Playing(..) => true,
            Phase::Still(_, pts, _) => !pts.is_empty(),
            _ => false,
        }
    }

    /// Whether the terminal should now be asked for every movement of the pointer, or told to
    /// stop, if that is not what it was last told.
    pub fn motion_change(&mut self) -> Option<bool> {
        let want = self.wants_motion();
        (want != std::mem::replace(&mut self.motion, want)).then_some(want)
    }

    /// The terminal was reset (a suspend): what it was told is gone.
    pub fn forget_motion(&mut self) {
        self.motion = false;
    }

    /// The pointer moved, or pressed, at `col` and `row` of the picture's cells (they may be
    /// outside it). Near the hat it leans toward the pointer and parts under it; a press pokes.
    pub fn touch(&mut self, ms: u64, col: i32, row: i32, press: bool) {
        if !self.wants_motion() {
            return;
        }
        let t = &mut self.touch;
        if !t.live {
            (t.eased, t.live) = (ms, true);
        }
        let at = (col as f32 + 0.5, row as f32 + 0.5);
        t.inside =
            (-NEAR..W as f32 + NEAR).contains(&at.0) && (-2.0..H as f32 + 2.0).contains(&at.1);
        if t.inside {
            (t.at, t.moved) = (at, ms);
            if press {
                t.poke = Some((ms, at.0, at.1));
            }
        }
        self.ease(ms);
    }

    /// Bring the strength to where the pointer says it should be.
    fn ease(&mut self, ms: u64) {
        let t = &mut self.touch;
        let dt = (ms.saturating_sub(t.eased) as f32 / 1000.0).min(0.1);
        let here = t.inside && ms.saturating_sub(t.moved) < HOLD;
        let goal = if here { 1.0 } else { 0.0 };
        let rate = if here { 14.0 } else { 5.0 };
        t.strength += (goal - t.strength) * (1.0 - (-rate * dt).exp());
        t.eased = ms;
        if t.poke.is_some_and(|(at, ..)| ms.saturating_sub(at) > POKE) {
            t.poke = None;
        }
        if !here && t.strength < 0.01 && t.poke.is_none() {
            *t = Touch::default();
        }
    }

    fn fx(&self, ms: u64) -> Fx {
        let t = &self.touch;
        Fx {
            at: t.at,
            strength: t.strength,
            poke: t
                .poke
                .map(|(at, x, y)| (ms.saturating_sub(at) as f32 / 1000.0, x, y)),
            clock: ms as f32 / 1000.0,
        }
    }

    /// What to draw at `ms`, if anything. `calm` is that the screen is the empty start of a
    /// session; once it is not, this is over for good. `config` is wizard's, read on the tick
    /// that starts it. With `reduced` the still is all there is.
    pub fn rows(
        &mut self,
        ms: u64,
        calm: bool,
        config: Option<&Path>,
        reduced: bool,
    ) -> Option<Arc<[Line]>> {
        if !calm {
            self.phase = Phase::Gone;
            self.touch = Touch::default();
        }
        if self.touch.live {
            self.ease(ms);
        }
        let fx = self.fx(ms);
        match &mut self.phase {
            Phase::Fresh => self.phase = Phase::Starting,
            Phase::Starting if !enabled(config) => self.phase = Phase::Gone,
            Phase::Starting if reduced => self.phase = Phase::Still(still(), Vec::new(), None),
            Phase::Starting => self.phase = Phase::Playing(ms, points(), None),
            Phase::Playing(since, pts, last) => {
                let t = ms.saturating_sub(*since);
                if t >= DONE {
                    self.phase = Phase::Still(still(), std::mem::take(pts), None);
                } else {
                    return Some(step(pts, last, t, t, fx));
                }
            }
            Phase::Still(rows, pts, last) => {
                return Some(if self.touch.live {
                    step(pts, last, ms, DONE, fx)
                } else {
                    rows.clone()
                });
            }
            Phase::Gone => {}
        }
        match &self.phase {
            Phase::Playing(_, pts, _) => Some(paint(pts, 0.0, fx).into()),
            Phase::Still(rows, ..) => Some(rows.clone()),
            _ => None,
        }
    }
}

/// The picture at `t` ms of the animation, made again only when the step of the time changes:
/// a key pressed between two steps draws the picture it already has. `at` is what the step is of.
fn step(
    pts: &[Point],
    last: &mut Option<(u64, Arc<[Line]>)>,
    at: u64,
    t: u64,
    fx: Fx,
) -> Arc<[Line]> {
    let n = at / STEP;
    if last.as_ref().is_none_or(|(was, _)| *was != n) {
        *last = Some((n, paint(pts, t as f32 / 1000.0, fx).into()));
    }
    last.as_ref()
        .map(|(_, rows)| rows.clone())
        .unwrap_or_default()
}

/// The rows to draw in the empty start of a session, when there is a place for them.
/// `pieces` is how many the transcript has: the one row with the version in it.
pub fn show(app: &mut App, pieces: usize) -> Option<Arc<[Line]>> {
    // it needs the room: the picture, the header and the composer
    let calm = app.fullscreen
        && app.cols >= W
        && app.rows >= H + 7
        && pieces <= 1
        && !app.spoken
        && app.log.is_empty()
        && app.turn.is_none()
        && app.pending.is_none()
        && app.payout.is_none()
        && app.hold.is_none()
        && app.view.is_none()
        && app.menu.is_none()
        && !app.help
        && !app.status;
    let (ms, reduced) = (app.ms(), app.reduced());
    app.splash
        .rows(ms, calm, app.vim_config.as_deref(), reduced)
}

/// The dim line under the hat: what is new on the first launch after an update, else the
/// last session in this directory. Nothing in a directory with no earlier session.
pub fn note(app: &App) -> Option<Line> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let text = app
        .news
        .clone()
        .or_else(|| crate::news::last_here(&app.sessions, &app.cwd, &app.session_id, now))?;
    Some(Line::new(vec![span(text, style::dim())]))
}

/// `[ui] splash = false` in wizard's config turns it off.
pub fn enabled(config: Option<&Path>) -> bool {
    let off = || {
        let doc: toml_edit::DocumentMut = std::fs::read_to_string(config?).ok()?.parse().ok()?;
        doc.get("ui")?.get("splash")?.as_bool()
    };
    off() != Some(false)
}

/// What it is when it is done.
pub fn still() -> Arc<[Line]> {
    paint(&points(), DONE as f32 / 1000.0, Fx::default()).into()
}

fn noise(seed: u32) -> impl FnMut() -> f32 {
    let mut s = seed;
    move || {
        s = s.wrapping_add(0x6d2b_79f5);
        let mut t = s;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        (t ^ (t >> 14)) as f32 / 4_294_967_296.0
    }
}

/// A brim whose edge turns up, and a cone whose top third bends over, spread evenly over both
/// so there is no grid for the cells to beat against.
fn points() -> Vec<Point> {
    let mut r = noise(11);
    let gold = std::f32::consts::PI * (3.0 - 5f32.sqrt());
    let brim = POINTS * 3 / 10;
    (0..POINTS)
        .map(|i| {
            let a = i as f32 * gold;
            let (at, normal, amb, lit) = if i < brim {
                let u = (i as f32 + 0.5) / brim as f32;
                let rad = (0.14 + u * (1.38f32 * 1.38 - 0.14)).sqrt();
                let lip = (rad - 1.1).max(0.0) * 0.5;
                // dim, and bright only along the rim
                let rim = smooth((rad - 1.12) / 0.2);
                let normal = [-a.cos() * lip * 3.0, 1.0, -a.sin() * lip * 3.0];
                (
                    [a.cos() * rad, lip, a.sin() * rad],
                    normal,
                    0.2,
                    0.5 + 1.2 * rim,
                )
            } else {
                let h = ((i - brim) as f32 / (POINTS - brim) as f32).powf(1.5);
                let rad = 0.07 + 0.39 * (1.0 - h).powf(1.25);
                // the top bends over to the right and down
                let bend = ((h - 0.8) / 0.2).max(0.0).powi(2);
                let at = [
                    a.cos() * rad + 0.5 * bend,
                    1.45 * h - 0.55 * bend,
                    a.sin() * rad,
                ];
                (at, [a.cos(), 0.3, a.sin()], 0.12, 1.4)
            };
            let len = normal.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
            // scattered in a ball around it, and later the higher up it is
            let (up, around) = (r() * 2.0 - 1.0, r() * std::f32::consts::TAU);
            let (flat, far) = ((1.0 - up * up).sqrt(), 0.5 + r());
            Point {
                at,
                from: [
                    around.cos() * flat * far,
                    up * far,
                    around.sin() * flat * far,
                ],
                normal: normal.map(|v| v / len),
                amb,
                lit,
                wait: WAIT * (0.7 * (at[1] / 1.2).clamp(0.0, 1.0) + 0.3 * r()),
            }
        })
        .collect()
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// How far a point is on its way, over `u` (0 to 1) of its time: it overshoots a little and
/// rings down, and is exactly there at the end.
fn spring(u: f32) -> f32 {
    let x = u * SPRING;
    let s = 1.0 - (-6.0 * x).exp() * ((10.0 * x).cos() + 0.6 * (10.0 * x).sin());
    s + (1.0 - s) * smooth((u - 0.8) / 0.2)
}

/// The picture `t` seconds in, one line per row, `W` cells wide.
fn paint(pts: &[Point], t: f32, fx: Fx) -> Vec<Line> {
    let turn = 1.0 - smooth(t / (DONE as f32 / 1000.0));
    // it turns and leans toward the pointer: right of the middle faces right, below leans up
    let lean = |v: f32, half: f32| ((v - half) / half).clamp(-1.2, 1.2) * fx.strength;
    let yaw = YAW - TURN * turn * turn + lean(fx.at.0, W as f32 / 2.0) * 0.5;
    let pitch = (PITCH + lean(fx.at.1, H as f32 / 2.0) * 0.12).max(0.0);
    let (cy, sy) = (yaw.cos(), yaw.sin());
    let (cp, sp) = (pitch.cos(), pitch.sin());
    let rot = |v: [f32; 3]| {
        let (x, z) = (v[0] * cy + v[2] * sy, -v[0] * sy + v[2] * cy);
        [x, v[1] * cp - z * sp, v[1] * sp + z * cp]
    };
    let light = {
        let n = LIGHT.iter().map(|v| v * v).sum::<f32>().sqrt();
        LIGHT.map(|v| v / n)
    };
    // where each point lands in cells, how near it is, and how much light it gives
    let mut seen = Vec::with_capacity(pts.len());
    let mut near = [f32::MIN; W * H];
    for p in pts {
        let s = spring(((t - p.wait) / SPRING).clamp(0.0, 1.0));
        let q = rot(std::array::from_fn(|k| {
            p.from[k] + (p.at[k] - p.from[k]) * s
        }));
        let n = rot(p.normal);
        // the far side of the hat is hidden by the near side
        if n[2] < -0.15 {
            continue;
        }
        let d = 1.0 / (3.4 - q[2]);
        let x = W as f32 / 2.0 + q[0] * 3.4 * d * SCALE;
        let y = H as f32 / 2.0 - (q[1] - MIDDLE) * 3.4 * d * SCALE / 2.0;
        let (x, y) = shove(x, y, &fx);
        if let Some(c) = cell(x, y) {
            near[c] = near[c].max(q[2]);
        }
        let facing = n[0] * light[0] + n[1] * light[1] + n[2] * light[2];
        // a surface seen edge-on packs its points tight, so it counts for less
        let edge = 0.25 + 0.75 * n[2].abs();
        let l = (p.amb + p.lit * facing.max(0.0)) * edge;
        seen.push((x, y, q[2], l * (0.1 + 0.9 * s.clamp(0.0, 1.0))));
    }
    // spread over the four cells nearest, so it moves smoothly instead of stepping
    let mut ink = [0f32; W * H];
    for (x, y, z, l) in seen {
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (c0, r0) = (fx.floor(), fy.floor());
        if cell(x, y).is_some_and(|c| z < near[c] - 0.12) {
            continue;
        }
        for (dc, wx) in [(0, 1.0 - (fx - c0)), (1, fx - c0)] {
            for (dr, wy) in [(0, 1.0 - (fy - r0)), (1, fy - r0)] {
                if let Some(c) = cell(c0 + dc as f32 + 0.5, r0 + dr as f32 + 0.5) {
                    ink[c] += wx * wy * l;
                }
            }
        }
    }
    (0..H)
        .map(|r| {
            let mut spans: Vec<Span> = Vec::new();
            let mut run = (String::new(), 0u8);
            for c in 0..W {
                let v = 1.0 - (-ink[r * W + c] * 0.4).exp();
                let (glyph, level) = match v {
                    v if v < 0.08 => (' ', run.1),
                    v => (
                        RAMP[(1 + (v.powf(1.3) * 10.0) as usize).min(10)],
                        2 + (v * 22.0) as u8,
                    ),
                };
                if level != run.1 {
                    if !run.0.is_empty() {
                        spans.push(span(std::mem::take(&mut run.0), glow(run.1)));
                    }
                    run.1 = level;
                }
                run.0.push(glyph);
            }
            spans.push(span(run.0.trim_end().to_string(), glow(run.1)));
            Line::new(spans)
        })
        .collect()
}

/// Where a point drawn at `(x, y)` goes with the pointer parting what is under it, and a
/// click's ring running through it and back.
fn shove(x: f32, y: f32, fx: &Fx) -> (f32, f32) {
    let (mut dx, mut dy) = (0.0, 0.0);
    let mut away = |from: (f32, f32), reach: f32, push: f32, ripple: f32| {
        // a cell is twice as tall as it is wide, so the same ground is twice the rows
        let (vx, vy) = (x - from.0, (y - from.1) * 2.0);
        let d = vx.hypot(vy).max(0.01);
        let near = (1.0 - d / reach).max(0.0);
        let m = push * near * near * (1.0 + ripple * (d * 0.8 - fx.clock * 14.0).sin());
        (dx, dy) = (dx + vx / d * m, dy + vy / d * m / 2.0);
    };
    if fx.strength > 0.0 {
        away(fx.at, 9.0, 3.0 * fx.strength, 0.5);
    }
    if let Some((age, px, py)) = fx.poke {
        away(
            (px, py),
            18.0,
            7.0 * (-5.0 * age).exp() * (16.0 * age).cos(),
            0.0,
        );
    }
    (x + dx, y + dy)
}

/// The index of the cell a position falls in, if it is in the picture.
fn cell(x: f32, y: f32) -> Option<usize> {
    let (c, r) = (x.floor(), y.floor());
    (c >= 0.0 && r >= 0.0 && c < W as f32 && r < H as f32).then(|| r as usize * W + c as usize)
}

fn glow(level: u8) -> ratatui::style::Style {
    style::glow(f64::from(level) / 24.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::termcap::Caps;

    fn app() -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Caps::from_lookup(&|_| None), std::env::temp_dir(), tx);
        (app.cols, app.rows) = (79, 30);
        app
    }

    fn text(rows: &[Line]) -> String {
        rows.iter().map(|l| l.text() + "\n").collect()
    }

    /// Runs it from the first draw to the end, 40 ms at a time.
    fn play(s: &mut Splash, config: Option<&Path>, reduced: bool) -> Vec<Option<Arc<[Line]>>> {
        (0..(DONE / 40 + 4))
            .map(|i| s.rows(i * 40, true, config, reduced))
            .collect()
    }

    #[test]
    fn the_still_is_the_same_every_time_and_fits_its_box() {
        let (a, b) = (still(), still());
        assert_eq!(text(&a), text(&b));
        assert_eq!(a.len(), H);
        assert!(a.iter().all(|l| l.width() <= W), "{}", text(&a));
        let art = text(&a);
        assert!(art.contains('@') && art.contains('·'), "{art}");
        // the hat has a brim wider than its cone and a tip above both
        let widths: Vec<usize> = a.iter().map(|l| l.text().trim().chars().count()).collect();
        assert!(
            widths[0] < widths[H / 2] && widths[H / 2] < widths[H - 3],
            "{widths:?}"
        );
    }

    #[test]
    fn settled_it_asks_for_no_more_frames() {
        let mut s = Splash::default();
        assert!(!s.moving());
        let seen = play(&mut s, None, false);
        assert!(seen[0].is_none(), "the first draw has nothing to show");
        assert!(seen[1].is_some());
        let last = seen.last().unwrap().as_ref().unwrap();
        assert_eq!(text(last), text(&still()));
        assert!(!s.moving(), "a still picture needs no ticks");
        // and it stays the one picture
        let again = s.rows(60_000, true, None, false).unwrap();
        assert!(Arc::ptr_eq(&again, last));
        assert!(!s.moving());
    }

    #[test]
    fn it_moves_before_it_settles() {
        let mut s = Splash::default();
        let seen = play(&mut s, None, false);
        let moving = seen.windows(2).filter(|w| match w {
            [Some(a), Some(b)] => text(a) != text(b),
            _ => false,
        });
        assert!(moving.count() >= 15);
    }

    #[test]
    fn reduced_motion_shows_the_still_and_never_ticks() {
        let mut s = Splash::default();
        assert!(s.rows(0, true, None, true).is_none());
        assert!(s.moving(), "the start is one tick away");
        let shown = s.rows(40, true, None, true).unwrap();
        assert_eq!(text(&shown), text(&still()));
        assert!(!s.moving());
    }

    #[test]
    fn the_config_turns_it_off() {
        let dir = std::env::temp_dir().join(format!("splash-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (off, on) = (dir.join("off.toml"), dir.join("on.toml"));
        std::fs::write(&off, "[ui]\nvim = true\nsplash = false\n").unwrap();
        std::fs::write(&on, "[ui]\nvim = true\n").unwrap();
        let mut s = Splash::default();
        assert!(play(&mut s, Some(&off), false).iter().all(Option::is_none));
        assert!(!s.moving());
        let mut s = Splash::default();
        assert!(play(&mut s, Some(&on), false).iter().any(Option::is_some));
        // a config that is not there is the default
        assert!(enabled(Some(&dir.join("none.toml"))) && enabled(None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn it_is_gone_once_the_transcript_has_anything() {
        let mut app = app();
        assert!(
            show(&mut app, 1).is_none(),
            "nothing before the first frame is out"
        );
        assert!(show(&mut app, 1).is_some());
        assert!(app.splash.moving());
        // a message is said, and then it is not coming back, even if the transcript empties
        app.spoken = true;
        assert!(show(&mut app, 1).is_none());
        app.spoken = false;
        assert!(show(&mut app, 1).is_none());
        assert!(!app.splash.moving());
    }

    #[test]
    fn a_notice_or_a_small_terminal_or_inline_gets_none() {
        for (pieces, cols, rows, fullscreen) in [
            (2, 79, 30, true),
            (1, 40, 30, true),
            (1, 79, 14, true),
            (1, 79, 30, false),
        ] {
            let mut app = app();
            (app.cols, app.rows, app.fullscreen) = (cols, rows, fullscreen);
            assert!(show(&mut app, pieces).is_none() && show(&mut app, pieces).is_none());
            assert!(!app.splash.moving());
        }
        let mut resumed = app();
        resumed.splash.off();
        assert!(show(&mut resumed, 1).is_none() && !resumed.animating());
    }

    /// A splash that has played out, and the picture it settled to.
    fn settled() -> (Splash, Arc<[Line]>) {
        let mut s = Splash::default();
        play(&mut s, None, false);
        let still = s.rows(2_000, true, None, false).unwrap();
        assert!(!s.moving());
        (s, still)
    }

    /// Draws every 40 ms from `from` until it asks for nothing more. How long that took, and
    /// the last picture.
    fn settle(s: &mut Splash, from: u64) -> (u64, Arc<[Line]>) {
        let mut last = s.rows(from, true, None, false).unwrap();
        let mut ms = from;
        while s.moving() && ms < from + 5_000 {
            ms += 40;
            last = s.rows(ms, true, None, false).unwrap();
        }
        (ms - from, last)
    }

    #[test]
    fn a_pointer_over_the_hat_moves_it_and_it_settles_back_for_good() {
        let (mut s, still) = settled();
        s.touch(2_000, W as i32 / 2 + 6, H as i32 / 2, false);
        assert!(s.moving());
        let (mut during, mut ms) = (Vec::new(), 2_040);
        for x in [8, 10, 12] {
            s.touch(ms, W as i32 / 2 + x, H as i32 / 2, false);
            during.push(text(&s.rows(ms + 20, true, None, false).unwrap()));
            ms += 40;
        }
        assert!(during.iter().all(|d| *d != text(&still)), "{}", during[0]);
        assert_ne!(during[0], during[2], "it follows the pointer");
        // the pointer goes off the picture, and it eases back and asks for no more frames
        s.touch(ms, W as i32 + 40, 0, false);
        let (took, last) = settle(&mut s, ms + 20);
        assert!(took < 1_500, "{took}");
        assert!(Arc::ptr_eq(&last, &still), "back to the one still picture");
        assert!(!s.moving());
        // and a pointer that stops over it does the same
        s.touch(9_000, W as i32 / 2, H as i32 / 2, false);
        let (took, last) = settle(&mut s, 9_020);
        assert!(took < 1_500 && Arc::ptr_eq(&last, &still), "{took}");
    }

    #[test]
    fn a_click_pokes_it_and_it_settles_back() {
        let (mut s, still) = settled();
        s.touch(3_000, W as i32 / 2, H as i32 / 2, true);
        assert!(s.moving());
        let poked = s.rows(3_030, true, None, false).unwrap();
        assert_ne!(text(&poked), text(&still));
        let (took, last) = settle(&mut s, 3_060);
        assert!(took > 300 && took < 1_500, "{took}");
        assert!(Arc::ptr_eq(&last, &still));
        // a pointer far from the hat does nothing at all
        s.touch(6_000, -40, 30, true);
        assert!(!s.moving());
    }

    #[test]
    fn the_pointer_is_asked_for_only_while_the_hat_is_there() {
        let mut s = Splash::default();
        assert_eq!(s.motion_change(), None);
        s.rows(0, true, None, false);
        assert_eq!(s.motion_change(), None, "not before the first frame is out");
        s.rows(40, true, None, false);
        assert_eq!(s.motion_change(), Some(true));
        assert_eq!(s.motion_change(), None);
        play(&mut s, None, false);
        assert_eq!(s.motion_change(), None, "still on once it has settled");
        // the transcript has something: motion goes back to what it was
        assert!(s.rows(5_000, false, None, false).is_none());
        assert_eq!(s.motion_change(), Some(false));
        assert!(!s.moving());
        // a terminal that was reset forgets it, and is told again if it is still wanted
        let (mut s, _) = settled();
        assert_eq!(s.motion_change(), Some(true));
        s.forget_motion();
        assert_eq!(s.motion_change(), Some(true));
        // no motion to answer it: reduced, or off
        let mut r = Splash::default();
        play(&mut r, None, true);
        assert_eq!(r.motion_change(), None);
        r.touch(9, 5, 5, true);
        assert!(!r.moving());
    }
}
