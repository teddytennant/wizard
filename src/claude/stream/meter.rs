//! Token and cost accounting for `--max-budget-usd`.

use crate::agent::CancelHandle;
use crate::llm::usage::{
    Billing, PriceInputs, PriceSource, PricedTurn, TurnTokens, estimate_cost, long_prompt_surcharge,
};

use super::Price;

/// Adds up the tokens a run is billed for, prices them by the model each call
/// was made on, and cancels the turn in flight once the estimate passes the
/// limit.
#[derive(Debug, Default)]
pub struct Meter {
    /// The run's own model and price, for a call that does not say.
    model: String,
    price: Price,
    limit: Option<f64>,
    cancel: Option<CancelHandle>,
    /// Everything billed so far. `prompt` includes both cache counts.
    pub total: TurnTokens,
    /// The total split by what it was billed as, in the order first seen.
    lines: Vec<Line>,
    exceeded: bool,
}

/// One model's share of a run.
#[derive(Debug)]
struct Line {
    model: String,
    price: Price,
    tokens: TurnTokens,
    /// What single calls cost over the price of the total: long prompts.
    surcharge: f64,
}

fn inputs<'a>(model: &'a str, price: &'a Price) -> PriceInputs<'a> {
    PriceInputs {
        model,
        endpoint: &price.endpoint,
        usd_per_mtok_in: price.usd_per_mtok_in,
        usd_per_mtok_out: price.usd_per_mtok_out,
        self_hosted: price.self_hosted,
    }
}

impl Line {
    fn priced(&self) -> PricedTurn {
        let mut priced = estimate_cost(self.tokens, &inputs(&self.model, &self.price));
        priced.usd += self.surcharge;
        priced
    }
}

/// What one model was billed for, as a result lists it.
pub struct ModelUse {
    pub model: String,
    pub tokens: TurnTokens,
    pub cost_usd: Option<f64>,
}

impl Meter {
    pub fn new(model: &str, price: Price, limit: Option<f64>) -> Self {
        Self {
            model: model.to_string(),
            price,
            limit,
            ..Self::default()
        }
    }

    pub fn set_cancel(&mut self, cancel: CancelHandle) {
        self.cancel = Some(cancel);
    }

    /// Whether the estimate has passed the limit.
    pub fn exceeded(&self) -> bool {
        self.exceeded
    }

    /// Estimated cost so far, in USD. A model with no known price is billed at
    /// the fallback rate, an over-estimate, which is the safe side for
    /// `--max-budget-usd` and the wrong one to report.
    pub fn cost_usd(&self) -> f64 {
        // an empty sum of floats is -0.0, which JSON prints with its sign
        self.lines
            .iter()
            .map(|line| line.priced().usd)
            .fold(0.0, |sum, usd| sum + usd)
    }

    /// The first model whose price is the fallback's guess.
    fn guessed(&self) -> Option<&str> {
        let guess = |model: &str, price: &Price| {
            estimate_cost(TurnTokens::default(), &inputs(model, price)).source
                == PriceSource::Fallback
        };
        if self.lines.is_empty() {
            return guess(&self.model, &self.price).then_some(&self.model);
        }
        self.lines
            .iter()
            .find(|line| guess(&line.model, &line.price))
            .map(|line| line.model.as_str())
    }

    /// The cost to report: `None` when a price is the fallback's guess.
    /// Under `--max-budget-usd` the guess is what the run is held to, so it is
    /// reported: a run cannot stop on a number nobody may see.
    pub fn known_cost_usd(&self) -> Option<f64> {
        (self.guessed().is_none() || self.limit.is_some()).then(|| self.cost_usd())
    }

    /// Each model's share, or the run's own model at nothing before any call.
    pub fn by_model(&self) -> Vec<ModelUse> {
        let mut out: Vec<ModelUse> = Vec::new();
        for line in &self.lines {
            let priced = line.priced();
            let cost = (priced.source != PriceSource::Fallback || self.limit.is_some())
                .then_some(priced.usd);
            match out.iter_mut().find(|used| used.model == line.model) {
                Some(used) => {
                    used.tokens.add(line.tokens);
                    used.cost_usd = used.cost_usd.zip(cost).map(|(a, b)| a + b);
                }
                None => out.push(ModelUse {
                    model: line.model.clone(),
                    tokens: line.tokens,
                    cost_usd: cost,
                }),
            }
        }
        if out.is_empty() {
            out.push(ModelUse {
                model: self.model.clone(),
                tokens: TurnTokens::default(),
                cost_usd: self.known_cost_usd(),
            });
        }
        out
    }

    /// What a budget is counting when the model has no known price.
    pub fn guess_warning(&self) -> Option<String> {
        self.limit?;
        let model = self.guessed()?;
        let (input, output) = crate::llm::usage::FALLBACK_RATES;
        Some(format!(
            "no known price for {model}: --max-budget-usd counts it at ${input} in and \
             ${output} out per million tokens (set usd_per_mtok_in and usd_per_mtok_out \
             on the provider for its real price)"
        ))
    }

    /// The reasoning part of a call already counted. It is inside that call's
    /// completion tokens, so it changes no cost.
    pub fn add_reasoning(&mut self, tokens: u64, billed_by: Option<&Billing>) {
        let model = billed_by.map_or(self.model.as_str(), |billing| &billing.model);
        if let Some(line) = self.lines.iter_mut().find(|line| line.model == model) {
            line.tokens.reasoning += tokens;
            self.total.reasoning += tokens;
        }
    }

    /// Count one model call. Returns true the moment the limit is crossed.
    pub fn add(&mut self, call: TurnTokens, billed_by: Option<&Billing>) -> bool {
        let (model, price) = match billed_by {
            Some(billing) => {
                let rates = billing.list_rates();
                (
                    billing.model.as_str(),
                    Price {
                        endpoint: billing.endpoint.clone(),
                        usd_per_mtok_in: rates.0,
                        usd_per_mtok_out: rates.1,
                        self_hosted: billing.self_hosted,
                    },
                )
            }
            None => (self.model.as_str(), self.price.clone()),
        };
        let surcharge = long_prompt_surcharge(call, &inputs(model, &price));
        self.total.add(call);
        let at = self
            .lines
            .iter()
            .position(|line| line.model == model && line.price == price);
        let at = match at {
            Some(at) => at,
            None => {
                self.lines.push(Line {
                    model: model.to_string(),
                    price,
                    tokens: TurnTokens::default(),
                    surcharge: 0.0,
                });
                self.lines.len() - 1
            }
        };
        self.lines[at].tokens.add(call);
        self.lines[at].surcharge += surcharge;
        let crossed = !self.exceeded && self.limit.is_some_and(|limit| self.cost_usd() >= limit);
        if crossed {
            self.exceeded = true;
            if let Some(cancel) = &self.cancel {
                cancel.cancel();
            }
        }
        crossed
    }
}

/// The tokens one `AgentEvent::Usage` reports and what they are billed as, or
/// `None` for any other event.
pub fn usage(event: &crate::agent::AgentEvent) -> Option<(TurnTokens, Option<&Billing>)> {
    match event {
        crate::agent::AgentEvent::Usage {
            prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            cache_write_tokens,
            cache_write_1h_tokens,
            billed_by,
            ..
        } => Some((
            TurnTokens {
                prompt: *prompt_tokens,
                completion: *completion_tokens,
                cache_read: *cache_read_tokens,
                cache_write: *cache_write_tokens,
                cache_write_1h: *cache_write_1h_tokens,
                reasoning: 0,
            },
            billed_by.as_deref(),
        )),
        _ => None,
    }
}

/// The part of a prompt billed at the full input rate: Claude Code's
/// `input_tokens`, which leaves out both cache counts.
pub fn fresh_input(tokens: &TurnTokens) -> u64 {
    tokens
        .prompt
        .saturating_sub(tokens.cache_read)
        .saturating_sub(tokens.cache_write)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::stream::Price;

    #[test]
    fn a_run_with_no_call_costs_zero_without_a_sign() {
        let meter = Meter::new("m", Price::default(), None);
        assert!(meter.cost_usd().is_sign_positive());
    }
}
