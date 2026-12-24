//! Token and cost accounting for `--max-budget-usd`.

use crate::agent::CancelHandle;
use crate::llm::usage::{
    PriceInputs, PriceSource, PricedTurn, TurnTokens, estimate_cost, long_prompt_surcharge,
};

use super::Price;

/// Adds up the tokens a run is billed for, prices them, and cancels the turn
/// in flight once the estimate passes the limit.
#[derive(Debug, Default)]
pub struct Meter {
    model: String,
    price: Price,
    limit: Option<f64>,
    cancel: Option<CancelHandle>,
    /// Everything billed so far. `prompt` includes both cache counts.
    pub total: TurnTokens,
    /// What single calls cost over the price of the total: long prompts.
    surcharge: f64,
    exceeded: bool,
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

    fn inputs(&self) -> PriceInputs<'_> {
        PriceInputs {
            model: &self.model,
            endpoint: &self.price.endpoint,
            usd_per_mtok_in: self.price.usd_per_mtok_in,
            usd_per_mtok_out: self.price.usd_per_mtok_out,
            self_hosted: self.price.self_hosted,
        }
    }

    fn priced(&self) -> PricedTurn {
        let mut priced = estimate_cost(self.total, &self.inputs());
        priced.usd += self.surcharge;
        priced
    }

    /// Estimated cost so far, in USD. A model with no known price is billed at
    /// the fallback rate, an over-estimate, which is the safe side for
    /// `--max-budget-usd` and the wrong one to report.
    pub fn cost_usd(&self) -> f64 {
        self.priced().usd
    }

    /// The cost to report: `None` when the price is the fallback's guess.
    /// Under `--max-budget-usd` the guess is what the run is held to, so it is
    /// reported: a run cannot stop on a number nobody may see.
    pub fn known_cost_usd(&self) -> Option<f64> {
        let priced = self.priced();
        (priced.source != PriceSource::Fallback || self.limit.is_some()).then_some(priced.usd)
    }

    /// What a budget is counting when the model has no known price.
    pub fn guess_warning(&self) -> Option<String> {
        (self.limit.is_some() && self.priced().source == PriceSource::Fallback).then(|| {
            let (input, output) = crate::llm::usage::FALLBACK_RATES;
            format!(
                "no known price for {}: --max-budget-usd counts it at ${input} in and \
                 ${output} out per million tokens (set usd_per_mtok_in and usd_per_mtok_out \
                 on the provider for its real price)",
                self.model
            )
        })
    }

    /// Count one model call. Returns true the moment the limit is crossed.
    pub fn add(&mut self, call: TurnTokens) -> bool {
        self.total.prompt += call.prompt;
        self.total.completion += call.completion;
        self.total.cache_read += call.cache_read;
        self.total.cache_write += call.cache_write;
        self.total.cache_write_1h += call.cache_write_1h;
        self.surcharge += long_prompt_surcharge(call, &self.inputs());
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

/// The tokens one `AgentEvent::Usage` reports, or `None` for any other event.
pub fn tokens(event: &crate::agent::AgentEvent) -> Option<TurnTokens> {
    match *event {
        crate::agent::AgentEvent::Usage {
            prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            cache_write_tokens,
            cache_write_1h_tokens,
        } => Some(TurnTokens {
            prompt: prompt_tokens,
            completion: completion_tokens,
            cache_read: cache_read_tokens,
            cache_write: cache_write_tokens,
            cache_write_1h: cache_write_1h_tokens,
            reasoning: 0,
        }),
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
