//! Whether moving a session to the other tier would cost more than the cache it
//! leaves behind is worth: the `cache_aware` check of a stage router.
//!
//! The token estimate is `switchyard-costs`' predictor, fed from the calls the
//! session's pin has recorded. The prices are the ones spend tracking uses.
//! Only the comparison is written here, and it follows `switchyard-libsy`'s
//! private `cache_aware` check.
//!
//! No estimate means no opinion: with too short a history, or a tier without a
//! price, the move stands.

use std::time::Duration;

use serde_json::Value;
use switchyard_costs::session::{
    ModelCallObservation, ModelId, ObservedCall, SessionCall, SessionState, Usage,
};

use super::{
    store::{upstream_identity, UsageRecord, UsageSnapshot},
    StageTier,
};
use crate::accounts::UpstreamSkips;
use crate::adapters::anthropic::effective_upstream_model;
use crate::config::{Config, StageRouterConfig};
use crate::gateway::spend::pricing::{self, PriceTable, Rates};
use crate::proxy::failover::drop_skipped_routes;
use crate::routing::resolve_target_chain;

/// One request's inputs to the check, besides the history its pin holds.
#[derive(Clone, Copy)]
pub(crate) struct CacheCheck<'a> {
    pub config: &'a Config,
    pub router: &'a StageRouterConfig,
    pub prices: &'a PriceTable,
    pub request: &'a Value,
    /// The refusal skip windows dispatch reads.
    pub skips: &'a UpstreamSkips,
    /// The id of the `[[models]]` entry that carries the router.
    pub model: &'a str,
    /// Size of the inbound request body, as the history measures it.
    pub prompt_bytes: usize,
}

impl CacheCheck<'_> {
    /// Whether the session must stay on `from` instead of moving to `to`.
    /// `usage` holds its calls.
    pub(super) fn blocks(&self, usage: &UsageSnapshot, from: StageTier, to: StageTier) -> bool {
        let records = usage.records.as_slice();
        // The latest turn went unrecorded, or the newest record is another
        // tier's. Which cache is warm is then unknown.
        if !usage.latest_recorded || records.last().map(|record| record.tier) != Some(from) {
            return false;
        }
        let (Some(current), Some(destination)) = (self.priced(from), self.priced(to)) else {
            return false;
        };
        // A call of an upstream a tier no longer starts with says nothing about
        // its cache or price, and neither does what came before it. Cutting
        // there leaves every later record's predecessor as it was.
        let start = records
            .iter()
            .rposition(|record| {
                let tier = if record.tier == from {
                    &current
                } else {
                    &destination
                };
                record.upstream != tier.upstream
            })
            .map_or(0, |index| index + 1);
        let records = &records[start..];
        let prompt_bytes = u64::try_from(self.prompt_bytes).unwrap_or(u64::MAX);
        let Some(costs) = NextCall::estimate(
            records,
            prompt_bytes,
            (from, &current.rates),
            (to, &destination.rates),
        ) else {
            return false;
        };
        let limit = self.router.max_cache_penalty();
        let blocks = costs.exceeds(limit);
        // One macro call per level: a `tracing` callsite has a fixed level.
        macro_rules! log {
            ($level:ident) => {
                tracing::$level!(
                    router = %self.model,
                    current = %current.model,
                    destination = %destination.model,
                    blocked = blocks,
                    stay_usd = usd(costs.stay),
                    switch_usd = usd(costs.switch),
                    same_usage_usd = usd(costs.same_usage),
                    includes_output = costs.includes_output,
                    max_cache_penalty = limit,
                    "checked the cache cost of a tier move"
                )
            };
        }
        if blocks {
            log!(info);
        } else {
            log!(debug);
        }
        blocks
    }

    /// The model `tier`'s first upstream is sent and its rates, looked up with
    /// the arguments spend tracking bills that upstream's answer with. `None`
    /// also when dispatch would skip that upstream after a refusal: neither its
    /// cache nor its price is then the one the move would meet.
    fn priced(&self, tier: StageTier) -> Option<Priced> {
        let target = tier.target(self.router);
        let chain = resolve_target_chain(self.config, target, self.model);
        let (chain, first_skipped) = drop_skipped_routes(self.config, self.skips, chain);
        if first_skipped {
            return None;
        }
        let route = chain.into_iter().next()?;
        let upstream = upstream_identity(&route.provider, &route.upstream_model);
        let model = effective_upstream_model(self.config, &route, self.request);
        let rates = self.prices.resolve(&route.provider, &route.model, &model)?;
        Some(Priced {
            model,
            rates,
            upstream,
        })
    }
}

struct Priced {
    model: String,
    rates: Rates,
    /// [`upstream_identity`] of the first upstream.
    upstream: u64,
}

/// Estimated cost of the session's next call, in femto-USD.
#[derive(Debug, Clone, Copy, PartialEq)]
struct NextCall {
    /// On the current model.
    stay: f64,
    /// On the destination model.
    switch: f64,
    /// The current model's tokens at the destination's rates: the destination's
    /// bill if the move lost no cache.
    same_usage: f64,
    includes_output: bool,
}

impl NextCall {
    /// `None` when the history of either tier is too short to predict from.
    fn estimate(
        records: &[UsageRecord],
        prompt_bytes: u64,
        (from, from_rates): (StageTier, &Rates),
        (to, to_rates): (StageTier, &Rates),
    ) -> Option<Self> {
        let session = session(records)?;
        let predict = |tier| session.predict_usage(None, &tier_id(tier), prompt_bytes);
        let (current, destination) = (predict(from)?, predict(to)?);
        // All three costs must cover the same parts of the bill.
        let includes_output = current.output.is_some() && destination.output.is_some();
        let current = billed(&current.usage(includes_output));
        let destination = billed(&destination.usage(includes_output));
        Some(Self {
            stay: from_rates.cost_femto_usd(&current) as f64,
            switch: to_rates.cost_femto_usd(&destination) as f64,
            same_usage: to_rates.cost_femto_usd(&current) as f64,
            includes_output,
        })
    }

    /// Whether the move costs more than staying and more than `limit` times
    /// what it would cost without losing the cache.
    ///
    /// Comparing amounts instead of a ratio needs no division, so a free
    /// destination cannot divide by zero. The tolerance keeps a move exactly at
    /// the limit on the allowed side of rounding.
    fn exceeds(&self, limit: f64) -> bool {
        let allowed = self.stay.max(limit * self.same_usage);
        self.switch - allowed > 4.0 * f64::EPSILON * self.switch
    }
}

/// The predictor's view of `records`. The two tiers stand in for the models, and
/// every call is the root agent's: a history belongs to one agent already.
fn session(records: &[UsageRecord]) -> Option<SessionState> {
    let mut session = SessionState::new_without_trajectory("", Vec::new());
    for record in records {
        let mut call = SessionCall::new(ObservedCall {
            outcome: ModelCallObservation {
                selected_model: tier_id(record.tier),
                is_success: true,
                duration: Duration::ZERO,
                usage: Some(observed(record)),
            },
            request: SessionCall::empty_request(),
            response: None,
        });
        // Also creates the request metadata, without which the predictor does
        // not count the call as the root agent's.
        call.record_sent_request(u64::from(record.prompt_bytes));
        session.append_call(call).ok()?;
    }
    Some(session)
}

fn tier_id(tier: StageTier) -> ModelId {
    ModelId::new(tier.as_label())
}

/// Both sides count input without cache reads and writes, so the counts carry
/// over as they are. A cache read nobody reported stays absent, which the
/// predictor treats as no evidence; a reported zero is a miss.
///
/// A call after a gap keeps its size and output but says nothing about the
/// cache: its whole prompt counts as input.
fn observed(record: &UsageRecord) -> Usage {
    if record.after_gap {
        let prompt = u64::from(record.input)
            + u64::from(record.cache_read.unwrap_or(0))
            + u64::from(record.cache_creation);
        return Usage {
            input_tokens: Some(prompt),
            output_tokens: Some(record.output.into()),
            ..Usage::default()
        };
    }
    Usage {
        input_tokens: Some(record.input.into()),
        output_tokens: Some(record.output.into()),
        cache: Usage::cache_details(
            record.cache_read.map(u64::from),
            Some(record.cache_creation.into()),
        ),
        ..Usage::default()
    }
}

/// [`observed`] in the other direction: a prediction as the price table bills it.
fn billed(usage: &Usage) -> pricing::Usage {
    pricing::Usage {
        input_tokens: usage.input_tokens.unwrap_or(0),
        output_tokens: usage.output_tokens.unwrap_or(0),
        cache_read_input_tokens: usage.cached_input_tokens().unwrap_or(0),
        cache_creation_input_tokens: usage.cache_creation_input_tokens().unwrap_or(0),
    }
}

fn usd(femto_usd: f64) -> f64 {
    femto_usd / 1e15
}

#[cfg(test)]
mod tests;
