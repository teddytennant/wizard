//! What `kernel.rs` has to do, whoever or whatever wrote it.

use super::kernel::{Json, Map, canonical, lower, sha, strip};
use super::kernel_replay::replay;

/// The cases `lab/tests/kernel_fixture.py` wrote with core.py: the same
/// harness and the same next action, byte for byte, after every event.
///
/// After changing core.py, default.json or system.md, write them again with
/// `python3 lab/tests/kernel_fixture.py`.
#[test]
fn agrees_with_core_py_on_the_recorded_cases() {
    let cases = include_str!("../../tests/fixtures/kernel.jsonl");
    assert!(cases.lines().count() > 20);
    for line in cases.lines() {
        let case = Json::parse(line).unwrap();
        let name = case.str_at("name").unwrap();
        let model = case.str_at("model").unwrap();
        if case.at("refused").is_ok() {
            let harness = lower(case.at("spec").unwrap(), model);
            assert!(harness.is_err(), "{name} is not refused");
            continue;
        }
        let (harness, actions) = replay(&case).unwrap_or_else(|err| panic!("{name}: {err:#}"));
        assert_eq!(
            sha(&Json::Map(harness)),
            case.str_at("harness").unwrap(),
            "{name}: the compiled harness differs"
        );
        let got: Vec<String> = actions
            .iter()
            .map(|action| sha(&Json::parse(action).unwrap()))
            .collect();
        for (n, want) in case.list_at("next").unwrap().iter().enumerate() {
            assert_eq!(
                got.get(n).map(String::as_str),
                want.as_str(),
                "{name}: after event {n}"
            );
        }
        assert_eq!(got.len(), case.list_at("next").unwrap().len(), "{name}");
    }
}

/// Spellings Python gives that Rust's own formatting does not.
#[test]
fn writes_values_as_json_dumps_does() {
    for (read, written) in [
        ("1e-7", "1e-07"),
        ("2.9802322387695312e-08", "2.9802322387695312e-08"),
        ("1E16", "1e+16"),
        ("1e15", "1000000000000000.0"),
        ("0.0001", "0.0001"),
        ("0.00001", "1e-05"),
        ("1.0", "1.0"),
        ("-0.0", "-0.0"),
        ("-0", "0"),
        ("5e-324", "5e-324"),
        ("1.7976931348623157e308", "1.7976931348623157e+308"),
        ("123456789.125", "123456789.125"),
        (
            "123456789012345678901234567890",
            "123456789012345678901234567890",
        ),
        ("[NaN,-Infinity,1e999]", "[NaN,-Infinity,Infinity]"),
        (
            r#""\u0000\u001f\u007f\u2028\b\f\/""#,
            "\"\\u0000\\u001f\u{7f}\u{2028}\\b\\f/\"",
        ),
        (
            r#"{"\uffff":1,"\ud83d\ude00":2,"a":3,"a":4}"#,
            "{\"a\":4,\"\u{ffff}\":1,\"\u{1f600}\":2}",
        ),
    ] {
        assert_eq!(canonical(&Json::parse(read).unwrap()), written, "{read}");
    }
    for bad in ["", "01", "1.", "\"\\ud800\"", "{\"a\" 1}", "[1,]", "\"\n\""] {
        assert!(Json::parse(bad).is_err(), "{bad:?}");
    }
    assert!(Json::parse(&"[".repeat(100_000)).is_err());
}

#[test]
fn matches_patterns_as_fnmatch_does() {
    for (name, pattern, matches) in [
        ("claude-sonnet-5", "*sonnet*", true),
        ("claude", "c[l]aude*", true),
        ("x", "[!a-c]*", true),
        ("b", "[!a-c]*", false),
        ("[", "[", true),
        ("]", "[]a]", true),
        ("a]b", "a]*", true),
        ("a", "[z-a]", false),
        ("q", "[!z-a]", true),
        ("-", "[a-]", true),
        ("x", "[z-a!x]", false),
        ("y", "[z-a!x]", true),
        ("^", "[^a]", true),
        ("\\", "[\\]", true),
        ("a\nb", "a?b", true),
        ("abc", "a*b", false),
    ] {
        let layer = Json::from([("system", "matched".into())]);
        let models = Json::Map(Map(vec![(pattern.to_string(), layer)]));
        let harness = lower(&Json::from([("models", models)]), name).unwrap();
        let matched = harness.get("system").and_then(Json::as_str) == Some("matched");
        assert_eq!(matched, matches, "{name:?} {pattern:?}");
    }
}

#[test]
fn strips_what_python_strips() {
    assert_eq!(strip("\u{1c}\u{1f}\u{85}\u{a0} a \u{3000}"), "a");
    assert_eq!(strip("\u{200b}"), "\u{200b}");
}
