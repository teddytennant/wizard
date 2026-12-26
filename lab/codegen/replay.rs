//! One recorded or made-up case through the port, with every short cut it offers held against the
//! long way round. `cargo test` runs it on tests/fixtures/kernel.jsonl, `check.py` on thousands of
//! made-up logs, where core.py checks the actions themselves.

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use super::kernel::{Json, Map, State, canonical, lower};

/// The compiled harness, and the text of the action before any event, after one, after two, ...
pub fn replay(case: &Json) -> Result<(Map, Vec<String>)> {
    let harness = lower(case.at("spec")?, case.str_at("model")?)?;
    let log = case.list_at("log")?;
    // One is asked for the text of every action, as `wizard core` asks. The other is driven as a
    // run drives it, which never asks for that.
    let mut told = State::new(harness.clone(), case, &[])?;
    let mut run = State::new(harness.clone(), case, &[])?;
    // The third too, but nothing is asked of it besides: no short cut may lean on another having
    // been called.
    let mut bare = State::new(harness.clone(), case, &[])?;
    let mut actions = vec![step(&mut told, [&mut run, &mut bare]).context("before any event")?];
    for (n, event) in log.iter().enumerate() {
        if event.str_at("kind")? == "rewrite" && event.at("saved").is_ok() {
            rewrites(&mut run, event).with_context(|| format!("at event {n}"))?;
        }
        told.add(event)?;
        run.add(event)?;
        bare.add(event)?;
        actions.push(
            step(&mut told, [&mut run, &mut bare]).with_context(|| format!("after event {n}"))?,
        );
    }
    // And one is given the whole log at once, as when a run is continued.
    let mut whole = State::new(harness.clone(), case, log)?;
    ensure!(
        whole.action_text()? == actions[log.len()],
        "a state given the whole log does something else"
    );
    Ok((harness, actions))
}

fn step(told: &mut State, driven: [&mut State; 2]) -> Result<String> {
    let action = told.action_text()?.to_string();
    ensure!(
        told.action_text()? == action,
        "`action_text` changes when asked twice"
    );
    for run in driven {
        drive(run, &action)?;
    }
    Ok(action)
}

/// What a run asks for before it acts, held against the text of the action.
fn drive(run: &mut State, action: &str) -> Result<()> {
    let decided = canonical(&run.decide()?);
    let Some(request) = action
        .strip_prefix(r#"{"do":"sample","request":"#)
        .and_then(|rest| rest.strip_suffix('}'))
    else {
        ensure!(decided == action, "`decide` says {decided}, not {action}");
        return Ok(());
    };
    ensure!(
        decided == r#"{"do":"sample"}"#,
        "`decide` says {decided} where a sample is due"
    );
    let sha: String = Sha256::digest(request)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ensure!(run.request_sha()? == sha, "`request_sha` is wrong");
    let messages = run.messages_text()?;
    let after = request
        .find(r#","messages":"#)
        .map(|at| &request[at + r#","messages":"#.len()..]);
    ensure!(
        after.is_some_and(|rest| rest
            .strip_prefix(messages)
            .is_some_and(|rest| rest.starts_with(r#","model":"#))),
        "`messages_text` is not what the request has"
    );
    Ok(())
}

/// The event is what `rewrite` makes of its results, and `droppable` offers each of them.
fn rewrites(run: &mut State, event: &Json) -> Result<()> {
    let results = event.at("results")?.as_map().context("'results'")?;
    let every: Vec<i128> = (0..=run.step).collect();
    let offered = run.droppable(Some(&every))?;
    for (id, words) in &results.0 {
        ensure!(
            offered.get(id) == Some(words),
            "`droppable` does not offer '{id}' with the same words"
        );
        ensure!(run.answered(id), "`answered` does not know '{id}'");
    }
    let made = canonical(&run.rewrite(results.clone(), event.str_at("why")?)?);
    let want = canonical(event);
    ensure!(made == want, "`rewrite` makes {made}, not {want}");
    Ok(())
}
