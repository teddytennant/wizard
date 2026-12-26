//! Images the user sent, drawn under their message. Ghostty and kitty get the picture itself
//! through the kitty graphics protocol, sent inline so it works over ssh. Every other terminal
//! gets a one-row caption.
//!
//! The inline view writes the picture once, into the scrollback. The full-screen view redraws
//! every frame, so there the image is sent once as a virtual placement and its cells are drawn
//! as kitty's Unicode placeholders: ordinary text that scrolls, clips and redraws like any row.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use base64::Engine;

use crate::style;
use crate::termcap::{Caps, Term};
use crate::text::{plain, span, Line};
use ratatui::style::{Color, Style};

/// Tallest a picture is drawn, in rows.
const MAX_ROWS: usize = 16;
/// Widest a picture is drawn, in columns.
const MAX_COLS: usize = 64;
/// Longer sides are scaled down to this before they are sent, so a 4K screenshot is not
/// megabytes of base64 on every draw.
const MAX_PX: u32 = 1600;
/// How many pixels one column is taken to stand for, so a small icon stays small.
const PX_PER_COL: u32 = 9;
/// The kitty protocol caps one escape's payload at 4096 bytes.
const CHUNK: usize = 4096;

/// The images a message names as `@path`, in order, each once.
pub fn paths(text: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for word in text.split_whitespace() {
        if let Some(p) = word.strip_prefix('@').and_then(crate::paste::image_path) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// The terminal draws kitty graphics. tmux and screen drop them without passthrough, and
/// WezTerm has them off unless configured, so only the two that always have them say yes.
pub fn supported(caps: &Caps) -> bool {
    !caps.nested_mux && matches!(caps.term, Term::Ghostty | Term::Kitty)
}

/// The rows for one image: the picture with a caption under it, or the caption alone.
pub fn rows(path: &Path, cols: usize, draw: bool) -> Vec<Line> {
    let pic = if draw { load(path) } else { None };
    let Some(pic) = pic else {
        return vec![caption(path, None)];
    };
    let (c, r) = cells(pic.w, pic.h, cols);
    let mut first = Line::blank();
    // saved and restored around it so the row's own text starts where it always does
    let head = format!("a=T,f=100,q=2,C=1,c={c},r={r}");
    first.raw = format!("\x1b7\x1b[2C{}\x1b8", escape(&pic.png, &head));
    let mut out = vec![first];
    out.extend((1..r).map(|_| Line::blank()));
    out.push(caption(path, Some((pic.ow, pic.oh))));
    out
}

/// The same for a view that redraws: the escape that sends the image, to write once, and rows
/// of placeholder cells that show it wherever they are drawn. No escape means a caption alone.
pub fn placeholders(path: &Path, cols: usize, draw: bool) -> (String, Vec<Line>) {
    let pic = if draw { load(path) } else { None };
    let Some(pic) = pic else {
        return (String::new(), vec![caption(path, None)]);
    };
    let (c, r) = cells(pic.w, pic.h, cols);
    let id = image_id(path, c, r);
    let head = format!("a=T,U=1,i={id},f=100,q=2,c={c},r={r}");
    // the foreground color is the image's id
    let tag = Style::default().fg(Color::Rgb((id >> 16) as u8, (id >> 8) as u8, id as u8));
    let mut out: Vec<Line> = (0..r)
        .map(|y| {
            let cells: String = (0..c)
                .flat_map(|x| [PLACEHOLDER, DIACRITICS[y], DIACRITICS[x]])
                .collect();
            Line::new(vec![plain("  "), span(cells, tag)])
        })
        .collect();
    out.push(caption(path, Some((pic.ow, pic.oh))));
    (escape(&pic.png, &head), out)
}

/// A 24-bit id for one image at one size, its top bit set so its color is never one of the
/// sentinels `tint` and `style` read (red 0 to 2), so that the same picture laid out again at
/// another width is sent again rather than drawn at the old size.
fn image_id(path: &Path, c: usize, r: usize) -> u32 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (path, c, r).hash(&mut h);
    h.finish() as u32 & 0x7f_ffff | 0x80_0000
}

/// The character kitty draws a placeholder cell for.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The combining marks that number a placeholder's row and column, from kitty's
/// `rowcolumn-diacritics.txt`. Enough for [`MAX_COLS`].
const DIACRITICS: [char; MAX_COLS] = [
    '\u{305}', '\u{30D}', '\u{30E}', '\u{310}', '\u{312}', '\u{33D}', '\u{33E}', '\u{33F}',
    '\u{346}', '\u{34A}', '\u{34B}', '\u{34C}', '\u{350}', '\u{351}', '\u{352}', '\u{357}',
    '\u{35B}', '\u{363}', '\u{364}', '\u{365}', '\u{366}', '\u{367}', '\u{368}', '\u{369}',
    '\u{36A}', '\u{36B}', '\u{36C}', '\u{36D}', '\u{36E}', '\u{36F}', '\u{483}', '\u{484}',
    '\u{485}', '\u{486}', '\u{487}', '\u{592}', '\u{593}', '\u{594}', '\u{595}', '\u{597}',
    '\u{598}', '\u{599}', '\u{59C}', '\u{59D}', '\u{59E}', '\u{59F}', '\u{5A0}', '\u{5A1}',
    '\u{5A8}', '\u{5A9}', '\u{5AB}', '\u{5AC}', '\u{5AF}', '\u{5C4}', '\u{610}', '\u{611}',
    '\u{612}', '\u{613}', '\u{614}', '\u{615}', '\u{616}', '\u{617}', '\u{657}', '\u{658}',
];

fn caption(path: &Path, size: Option<(u32, u32)>) -> Line {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let size = size.map(|(w, h)| format!(" · {w}×{h}")).unwrap_or_default();
    Line::new(vec![
        plain("  "),
        span(format!("▣ {name}{size}"), style::dim()),
    ])
}

struct Pic {
    png: Vec<u8>,
    /// What is sent.
    w: u32,
    h: u32,
    /// What the file is.
    ow: u32,
    oh: u32,
}

/// The file as PNG bytes no larger than [`MAX_PX`] a side. A PNG that is small enough goes as
/// it is; anything else is decoded and encoded again.
fn load(path: &Path) -> Option<Pic> {
    let bytes = std::fs::read(path).ok()?;
    let reader = image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    let format = reader.format()?;
    let (ow, oh) = reader.into_dimensions().ok()?;
    if ow == 0 || oh == 0 {
        return None;
    }
    if format == image::ImageFormat::Png && ow.max(oh) <= MAX_PX {
        return Some(Pic {
            png: bytes,
            w: ow,
            h: oh,
            ow,
            oh,
        });
    }
    let mut img = image::load_from_memory_with_format(&bytes, format).ok()?;
    if ow.max(oh) > MAX_PX {
        img = img.thumbnail(MAX_PX, MAX_PX);
    }
    let mut png = Vec::new();
    img.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(Pic {
        png,
        w: img.width(),
        h: img.height(),
        ow,
        oh,
    })
}

/// Columns and rows for a `w`×`h` picture on a screen `cols` wide, taking a cell to be twice
/// as tall as it is wide.
fn cells(w: u32, h: u32, cols: usize) -> (usize, usize) {
    let room = cols.saturating_sub(4).clamp(1, MAX_COLS);
    let mut c = (w.div_ceil(PX_PER_COL) as usize).clamp(1, room);
    let rows_for = |c: usize| (c as f64 * h as f64 / w as f64 / 2.0).ceil() as usize;
    let mut r = rows_for(c).max(1);
    if r > MAX_ROWS {
        r = MAX_ROWS;
        c = ((r as f64 * 2.0 * w as f64 / h as f64).round() as usize).clamp(1, room);
    }
    (c, r)
}

/// The image sent as PNG in chunks, `head` saying what to do with it: here always transmit and
/// place in one go (`a=T`), scaled into `c`×`r` cells, with every reply turned off (`q=2`) so
/// nothing comes back as input.
fn escape(png: &[u8], head: &str) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    let chunks: Vec<&[u8]> = b64.as_bytes().chunks(CHUNK).collect();
    let mut out = String::with_capacity(b64.len() + chunks.len() * 16 + 48);
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        let data = std::str::from_utf8(chunk).unwrap_or_default();
        if i == 0 {
            out.push_str(&format!("\x1b_G{head},m={more};{data}\x1b\\"));
        } else {
            out.push_str(&format!("\x1b_Gm={more};{data}\x1b\\"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let p = dir.join(name);
        image::RgbImage::from_pixel(w, h, image::Rgb([200, 80, 40]))
            .save(&p)
            .unwrap();
        p
    }

    #[test]
    fn paths_finds_each_image_once() {
        let dir = tempfile::tempdir().unwrap();
        let a = png(dir.path(), "a.png", 4, 4);
        let text = format!("look @{} and @{} @/nowhere/b.png", a.display(), a.display());
        assert_eq!(
            paths(&text),
            vec![crate::paste::plain(a.canonicalize().unwrap())]
        );
    }

    #[test]
    fn a_picture_reserves_its_rows_and_carries_one_kitty_image() {
        let dir = tempfile::tempdir().unwrap();
        let p = png(dir.path(), "shot.png", 480, 320);
        let rows = rows(&p, 100, true);
        let (c, r) = cells(480, 320, 100);
        assert_eq!(rows.len(), r + 1);
        assert!(rows[0]
            .raw
            .starts_with("\x1b7\x1b[2C\x1b_Ga=T,f=100,q=2,C=1,"));
        assert!(rows[0].raw.contains(&format!("c={c},r={r},")));
        assert!(rows[0].raw.ends_with("\x1b\\\x1b8"));
        assert!(rows[1..].iter().all(|l| l.raw.is_empty()));
        let last: String = rows[r].spans.iter().map(|s| s.text.as_str()).collect();
        assert!(last.contains("shot.png · 480×320"), "{last}");
    }

    #[test]
    fn without_graphics_it_is_a_caption() {
        let dir = tempfile::tempdir().unwrap();
        let p = png(dir.path(), "shot.png", 40, 40);
        let rows = rows(&p, 100, false);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].raw.is_empty());
    }

    #[test]
    fn a_redrawn_picture_is_placeholder_cells_in_its_ids_color() {
        let dir = tempfile::tempdir().unwrap();
        let p = png(dir.path(), "shot.png", 480, 320);
        let (send, rows) = placeholders(&p, 100, true);
        let (c, r) = cells(480, 320, 100);
        let id = image_id(&p, c, r);
        assert!(send.starts_with(&format!("\x1b_Ga=T,U=1,i={id},f=100,q=2,c={c},r={r},")));
        assert_eq!(rows.len(), r + 1);
        assert!(rows.iter().all(|l| l.raw.is_empty()));
        let cell = &rows[2].spans[1];
        let rgb = Color::Rgb((id >> 16) as u8, (id >> 8) as u8, id as u8);
        assert_eq!(cell.style.fg, Some(rgb));
        let chars: Vec<char> = cell.text.chars().collect();
        assert_eq!(chars.len(), c * 3);
        assert_eq!(&chars[3..6], &[PLACEHOLDER, DIACRITICS[2], DIACRITICS[1]]);
        assert_eq!(crate::text::width(&cell.text), c);
        // laid out again at another size, it is another image
        assert_ne!(image_id(&p, c / 2, r / 2), id);
        let (send, rows) = placeholders(&p, 100, false);
        assert!(send.is_empty() && rows.len() == 1);
    }

    #[test]
    fn a_big_payload_is_split_into_chunks() {
        let e = escape(&vec![7u8; 10_000], "a=T");
        assert_eq!(e.matches("\x1b_G").count(), 4);
        assert_eq!(e.matches("m=1;").count(), 3);
        assert_eq!(e.matches("m=0;").count(), 1);
        assert!(e.split("\x1b_G").all(|c| c.len() <= CHUNK + 64));
    }

    #[test]
    fn a_large_image_is_scaled_down_before_it_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        let p = png(dir.path(), "big.png", 3200, 1000);
        let pic = load(&p).unwrap();
        assert_eq!((pic.w, pic.h), (1600, 500));
        assert_eq!((pic.ow, pic.oh), (3200, 1000));
    }

    #[test]
    fn cells_keep_the_shape_and_the_limits() {
        // 54 columns would want 18 rows, so it is cut to 16 and narrowed to keep the shape
        assert_eq!(cells(480, 320, 100), (48, 16));
        let (c, r) = cells(100, 2000, 100);
        assert!(r <= MAX_ROWS && c >= 1);
        let (c, _) = cells(4000, 100, 30);
        assert!(c <= 26);
        assert_eq!(cells(16, 16, 100), (2, 1));
    }
}
