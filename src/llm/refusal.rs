//! What to tell the user when Anthropic's safeguards decline a request.

/// The model declined and nothing answered in its place.
pub fn refused(model: Option<&str>, category: Option<&str>, explanation: Option<&str>) -> String {
    let who = model.unwrap_or("the model");
    with_explanation(
        format!(
            "safeguards flagged this request{}, and {who} did not answer it",
            in_category(category)
        ),
        explanation,
    )
}

/// The model declined and `fallback` answered instead. `sticks` when the
/// conversation stays on it.
pub fn fell_back(
    original: &str,
    fallback: &str,
    category: Option<&str>,
    explanation: Option<&str>,
    sticks: bool,
) -> String {
    let mut text = format!(
        "safeguards flagged this request{}: switched from {original} to {fallback}",
        in_category(category)
    );
    if !sticks {
        text.push_str(" for this reply");
    }
    with_explanation(text, explanation)
}

/// Whether a finish reason says the model declined.
pub fn is_refusal(done_reason: Option<&str>) -> bool {
    done_reason == Some("refusal")
}

fn in_category(category: Option<&str>) -> String {
    category
        .filter(|category| !category.is_empty())
        .map(|category| format!(" ({category})"))
        .unwrap_or_default()
}

fn with_explanation(text: String, explanation: Option<&str>) -> String {
    match explanation.map(str::trim).filter(|said| !said.is_empty()) {
        Some(said) => format!("{text}. {said}"),
        None => text,
    }
}
