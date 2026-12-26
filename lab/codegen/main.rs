//! What check.py builds around the generated kernel: the other side of `lab verify`, and with
//! `speed` the clock.

use std::hint::black_box;
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use anyhow::Result;
use sha2::{Digest, Sha256};
use kernel::{Json, Map, State, canonical, lower, plain, sha, strip, tools};

#[path = "../../src/agent/kernel.rs"]
#[allow(warnings)]
#[forbid(unsafe_code)]
mod kernel;
mod replay;

fn main() -> Result<()> {
    let lines = std::io::stdin().lock().lines();
    if std::env::args().nth(1).as_deref() == Some("speed") {
        return speed(&lines.collect::<std::io::Result<Vec<_>>>()?);
    }
    let mut out = std::io::stdout().lock();
    for line in lines {
        let answer = Json::parse(&line?).and_then(|case| {
            let (harness, actions) = replay::replay(&case)?;
            Ok((rest(&case, &harness)?, harness, actions))
        });
        let answer = match answer {
            Ok((rest, harness, actions)) => Json::from([
                ("rest", rest),
                ("harness", Json::Map(harness)),
                (
                    "next",
                    Json::List(actions.into_iter().map(Json::from).collect()),
                ),
            ]),
            Err(err) => Json::from([("error", format!("{err:#}").into())]),
        };
        writeln!(out, "{}", canonical(&answer))?;
        out.flush()?;
    }
    Ok(())
}

/// What Wizard asks of the kernel besides the next action, each as text, for check.py to compare.
fn rest(case: &Json, harness: &Map) -> Result<Json> {
    let log = case.list_at("log")?;
    let mut bare = harness.clone();
    plain(&mut bare)?;
    let state = State::new(harness.clone(), case, log)?;
    let texts = |of: &dyn Fn(&Json) -> Option<String>| {
        Json::List(log.iter().filter_map(of).map(Json::from).collect())
    };
    Ok(Json::from([
        ("log", texts(&|event| Some(canonical(event)))),
        ("sha", texts(&|event| Some(sha(event)))),
        (
            "strip",
            texts(&|event| Some(strip(event.str_at("text").ok()?).to_string())),
        ),
        ("plain", canonical(&Json::Map(bare)).into()),
        ("tools", canonical(&Json::List(tools(harness)?)).into()),
        (
            "droppable",
            canonical(&Json::Map(state.droppable(None)?)).into(),
        ),
        (
            "answered",
            texts(&|event| {
                let known = state.answered(event.str_at("id").ok()?);
                Some(known.to_string())
            }),
        ),
        ("unanswered", (!state.answered("no such call")).into()),
    ]))
}

/// A pass over the cases does what `wizard -p --harness` does with the kernel, and nothing else.
/// Prints the steps in one, the microseconds the best one took, and a digest of all it said in one
/// before those and one after.
fn speed(lines: &[String]) -> Result<()> {
    let said = || -> Result<String> {
        let mut digest = Sha256::new();
        for line in lines {
            pass(line, |text| digest.update(text))?;
        }
        Ok(digest.finalize().iter().map(|b| format!("{b:02x}")).collect())
    };
    let before = said()?;
    let (mut best, mut steps) = (Duration::MAX, 0);
    let began = Instant::now();
    let mut passes = 0;
    while passes < 5 || (began.elapsed() < Duration::from_secs(3) && passes < 1000) {
        let start = Instant::now();
        steps = 0;
        for line in lines {
            steps += pass(line, |text| {
                black_box(text);
            })?;
        }
        best = best.min(start.elapsed());
        passes += 1;
    }
    let micros = best.as_secs_f64() * 1e6;
    println!("{steps} {micros:.3} {before} {}", said()?);
    Ok(())
}

fn pass(line: &str, mut hear: impl FnMut(&str)) -> Result<usize> {
    let case = Json::parse(line)?;
    let harness = lower(case.at("spec")?, case.str_at("model")?)?;
    let mut state = State::new(harness, &case, &[])?;
    let log = case.list_at("log")?;
    for event in log {
        hear(&canonical(event));
        state.add(event)?;
        let action = state.decide()?;
        if action.str_at("do")? == "sample" {
            hear(&state.request_sha()?);
            hear(state.messages_text()?);
        }
    }
    Ok(log.len())
}
