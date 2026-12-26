//! Images in the composer: `@` references, pasted paths, staging and deleting.

use super::*;
use crate::platform::paths::Resolve as _;

#[test]
fn submit_attaches_image_at_refs() {
    let tmp = tempfile::tempdir().unwrap();
    // Minimal 1x1 PNG.
    let png = [
        0x89u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8,
        0xcf, 0xc0, 0x00, 0x00, 0x00, 0x03, 0x00, 0x01, 0x00, 0x05, 0xfe, 0xd4, 0xef, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    std::fs::write(tmp.path().join("shot.png"), png).unwrap();
    let mut app = app();
    app.project_root = tmp.path().to_path_buf();
    type_str(&mut app, "look at @shot.png");
    let action = press(&mut app, KeyCode::Enter);
    let Some(AppAction::Submit(prepared)) = action else {
        panic!("expected a submit, got {action:?}");
    };
    assert!(
        prepared.text.contains("[image: shot.png]"),
        "got: {}",
        prepared.text
    );
    assert_eq!(prepared.images.len(), 1);
    assert!(prepared.images[0].ends_with("shot.png"));
}

/// A 1x1 PNG for tests that only need a real image file on disk.
const MINI_PNG: [u8; 70] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x00, 0x03, 0x00, 0x01, 0x00, 0x05, 0xfe, 0xd4, 0xef, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[test]
fn pasting_image_paths_shows_numbered_indicators() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.png"), MINI_PNG).unwrap();
    std::fs::write(tmp.path().join("b.png"), MINI_PNG).unwrap();
    let mut app = app();
    app.project_root = tmp.path().to_path_buf();

    app.handle_paste(&tmp.path().join("a.png").display().to_string());
    app.handle_paste(&tmp.path().join("b.png").display().to_string());

    assert!(app.input.contains("[Image #1]"), "input: {}", app.input);
    assert!(app.input.contains("[Image #2]"), "input: {}", app.input);
    assert_eq!(app.pending_images.len(), 2);
}

#[test]
fn pasting_the_same_image_twice_stages_it_once() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.png"), MINI_PNG).unwrap();
    let mut app = app();
    app.project_root = tmp.path().to_path_buf();

    let token = tmp.path().join("a.png").display().to_string();
    app.handle_paste(&token);
    app.handle_paste(&token);

    assert_eq!(app.pending_images.len(), 1);
    assert!(!app.input.contains("[Image #2]"), "input: {}", app.input);
}

/// The whole point of staging a paste: the image leaves the composer on the
/// submitted prompt, which is what the turn turns into an `Image` block on the
/// user message. Without this the paste is a label in the input and nothing
/// else.
#[test]
fn submitting_sends_the_pasted_image_with_the_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let png = tmp.path().join("a.png");
    std::fs::write(&png, MINI_PNG).unwrap();
    let mut app = app();
    app.project_root = tmp.path().to_path_buf();

    app.handle_paste(&png.display().to_string());
    type_str(&mut app, " what is this");
    let action = press(&mut app, KeyCode::Enter);

    let Some(AppAction::Submit(prepared)) = action else {
        panic!("expected a submit, got {action:?}");
    };
    assert_eq!(prepared.images, vec![png.resolved().unwrap()]);
    assert!(prepared.text.ends_with("what is this"), "{}", prepared.text);
    assert!(
        app.pending_images.is_empty(),
        "the staging list was not drained"
    );
}

#[test]
fn clearing_the_composer_drops_staged_images() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.png"), MINI_PNG).unwrap();
    let mut app = app();
    app.project_root = tmp.path().to_path_buf();

    app.handle_paste(&tmp.path().join("a.png").display().to_string());
    assert_eq!(app.pending_images.len(), 1);

    app.clear_input();
    assert!(app.pending_images.is_empty());
    assert!(app.input.is_empty());
}

#[test]
fn backspace_deletes_a_pasted_image_token_in_one_press() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.png"), MINI_PNG).unwrap();
    let mut app = app();
    app.project_root = tmp.path().to_path_buf();

    app.handle_paste(&tmp.path().join("a.png").display().to_string());
    assert_eq!(app.input, "[Image #1]");
    assert_eq!(app.pending_images.len(), 1);
    assert_eq!(app.cursor, app.input.chars().count());

    // One Backspace at the end of the token removes the whole attachment.
    press(&mut app, KeyCode::Backspace);
    assert!(app.input.is_empty(), "input: {}", app.input);
    assert!(app.pending_images.is_empty());
    assert_eq!(app.cursor, 0);
}

#[test]
fn delete_removes_image_token_under_the_cursor() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.png"), MINI_PNG).unwrap();
    let mut app = app();
    app.project_root = tmp.path().to_path_buf();

    type_str(&mut app, "see ");
    app.handle_paste(&tmp.path().join("a.png").display().to_string());
    assert!(app.input.ends_with("[Image #1]"), "input: {}", app.input);

    // Park the cursor on the '[' of the token, then Delete.
    app.cursor = "see ".chars().count();
    press(&mut app, KeyCode::Delete);
    assert_eq!(app.input, "see ");
    assert!(app.pending_images.is_empty());
    assert_eq!(app.cursor, "see ".chars().count());
}

#[test]
fn deleting_one_image_renumbers_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.png"), MINI_PNG).unwrap();
    std::fs::write(tmp.path().join("b.png"), MINI_PNG).unwrap();
    let mut app = app();
    app.project_root = tmp.path().to_path_buf();

    app.handle_paste(&tmp.path().join("a.png").display().to_string());
    app.handle_paste(&tmp.path().join("b.png").display().to_string());
    assert_eq!(app.input, "[Image #1] [Image #2]");
    let first = app.pending_images[0].clone();
    let second = app.pending_images[1].clone();

    // Cursor after token #1; Backspace drops #1 and renumbers #2 → #1.
    app.cursor = "[Image #1]".chars().count();
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.input, " [Image #1]");
    assert_eq!(app.pending_images, vec![second]);
    assert!(!app.pending_images.contains(&first));
}

#[test]
fn sniff_identifies_supported_image_formats() {
    assert_eq!(sniff_image_ext(&MINI_PNG), Some("png"));
    assert_eq!(sniff_image_ext(&[0xff, 0xd8, 0xff, 0xe0]), Some("jpg"));
    assert_eq!(sniff_image_ext(b"GIF89a\x01\x00"), Some("gif"));
    let mut webp = b"RIFF".to_vec();
    webp.extend_from_slice(&[0x1a, 0x00, 0x00, 0x00]);
    webp.extend_from_slice(b"WEBPVP8 ");
    assert_eq!(sniff_image_ext(&webp), Some("webp"));
    assert_eq!(sniff_image_ext(b"not an image at all"), None);
    assert_eq!(sniff_image_ext(&[]), None);
}
