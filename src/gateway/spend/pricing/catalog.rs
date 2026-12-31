//! Built-in USD list prices and the canonical model-id normalizer they are
//! keyed by.
//!
//! The catalog is the fallback the spend meter prices with when no
//! `[[server.spend.pricing.overrides]]` row matches. It holds Anthropic's
//! published list prices in USD per million tokens; a deployment whose real
//! price differs states that with an override row rather than by patching this
//! table.

/// `(id, input, output, cache_read, cache_write)` in USD per million tokens.
///
/// Haiku 5.5 costs five times as much for prompts over 100,000 tokens, and a
/// row holds one rate per class. It carries the higher rates, so a spend limit
/// never counts less than the list price.
pub const LIST_PRICES: &[(&str, f64, f64, f64, f64)] = &[
    ("claude-opus-5-6", 4.0, 20.0, 0.2, 5.0),
    ("claude-opus-5-5", 4.0, 20.0, 0.2, 5.0),
    ("claude-sonnet-5-6", 2.0, 10.0, 0.1, 2.5),
    ("claude-sonnet-5-5", 2.0, 10.0, 0.1, 2.5),
    ("claude-haiku-5-5", 0.5, 2.5, 0.05, 0.625),
    ("claude-fable-5-2", 8.0, 40.0, 0.2, 10.0),
    ("claude-mythos-5-2", 8.0, 40.0, 0.2, 10.0),
    ("claude-fable-5-1", 10.0, 50.0, 0.25, 12.5),
    ("claude-mythos-5-1", 10.0, 50.0, 0.25, 12.5),
    ("claude-fable-5", 10.0, 50.0, 1.0, 12.5),
    ("claude-mythos-5", 10.0, 50.0, 1.0, 12.5),
    ("claude-opus-5", 5.0, 25.0, 0.5, 6.25),
    ("claude-opus-4-8", 5.0, 25.0, 0.5, 6.25),
    ("claude-opus-4-7", 5.0, 25.0, 0.5, 6.25),
    ("claude-opus-4-6", 5.0, 25.0, 0.5, 6.25),
    ("claude-sonnet-5", 2.0, 10.0, 0.2, 2.5),
    ("claude-sonnet-4-6", 3.0, 15.0, 0.3, 3.75),
    ("claude-haiku-4-5", 1.0, 5.0, 0.1, 1.25),
    ("claude-opus-4-5", 5.0, 25.0, 0.5, 6.25),
    ("claude-sonnet-4-5", 3.0, 15.0, 0.3, 3.75),
    ("claude-opus-4-1", 15.0, 75.0, 1.5, 18.75),
];

/// List price of one server-side web search, in femto-USD ($0.01 per request).
/// Per-request rather than per-token, so overrides never touch it.
pub const WEB_SEARCH_LIST_PRICE_FEMTO_USD: u64 = 10_000_000_000_000;

/// The built-in catalog id a provider-decorated model id refers to, or `None`
/// when the string is not a built-in at all.
///
/// Normalizes the decorations shunt actually sees: the `[1m]` context-window
/// hint Claude Code appends to the *client* model id, a Bedrock region prefix
/// and `anthropic.` namespace (`us.anthropic.claude-…`), a Bedrock
/// `-v<major>:<minor>` model-version suffix, a dated snapshot suffix in
/// either the Anthropic (`-20260217`) or Vertex (`@20251101`) form, and the
/// OpenRouter / Vercel AI Gateway form (`anthropic/claude-opus-4.8`), whose
/// `anthropic/` namespace is stripped and whose dotted version is hyphenated.
/// It deliberately does not fuzzy-match: an operator alias like
/// `my-sonnet-alias` resolves to `None` so the caller can tell "unpriceable"
/// from "priced by guess".
pub fn canonical_builtin_id(model: &str) -> Option<&'static str> {
    builtin_row(model).map(|(id, ..)| *id)
}

/// The whole `LIST_PRICES` row a decorated model id refers to. [`
/// canonical_builtin_id`] and the list-price lookup share this one scan rather
/// than each walking the table.
pub(super) fn builtin_row(model: &str) -> Option<&'static (&'static str, f64, f64, f64, f64)> {
    // The client model id can carry Claude Code's `[1m]` context-window hint,
    // which `routing::strip_context_window_hint` removes before route matching
    // and before forwarding upstream. Strip it here too, or `claude-opus-5[1m]`
    // — a string real clients send — would price at nothing.
    let lowered = crate::routing::strip_context_window_hint(model.trim()).to_ascii_lowercase();
    let mut rest = lowered.as_str();

    // OpenRouter and the Vercel AI Gateway namespace the model as
    // `anthropic/claude-opus-4.8` — the form README.md and docs/running.md
    // document for both. OpenRouter's `~anthropic/claude-sonnet-latest` names a
    // floating alias rather than a version, so it keeps its `~`, matches no
    // catalog row, and stays unpriceable.
    if let Some(tail) = rest.strip_prefix("anthropic/") {
        rest = tail;
    }

    // `us.anthropic.`, `eu.anthropic.`, `us-gov.anthropic.`, `anthropic.` —
    // every segment before `anthropic.` must be a bare region label. AWS region
    // labels are alphanumeric and may be hyphenated (`us-gov`), so accepting
    // only `[a-z]` left GovCloud inference-profile ids unnormalized.
    if let Some(index) = rest.find("anthropic.") {
        let prefix = &rest[..index];
        let region_prefix = prefix.is_empty()
            || (prefix.ends_with('.')
                && prefix.split_terminator('.').all(|segment| {
                    !segment.is_empty()
                        && segment
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-')
                }));
        if region_prefix {
            rest = &rest[index + "anthropic.".len()..];
        }
    }

    // Bedrock's `-v1:0` model version.
    if let Some((head, tail)) = rest.rsplit_once("-v") {
        if let Some((major, minor)) = tail.split_once(':') {
            if is_ascii_digits(major) && is_ascii_digits(minor) {
                rest = head;
            }
        }
    }

    // `-YYYYMMDD` / `@YYYYMMDD` snapshot.
    if let Some(index) = rest.rfind(['-', '@']) {
        let suffix = &rest[index + 1..];
        if suffix.len() == 8 && is_ascii_digits(suffix) {
            rest = &rest[..index];
        }
    }

    // Those same gateways spell the version with a dot (`claude-opus-4.8`)
    // where the catalog hyphenates it. Convert only a `<digit>.<digit>` pair,
    // so an id whose dot is not a version separator keeps it and simply does
    // not match.
    let hyphenated;
    if let Some(index) = rest.find('.') {
        let bytes = rest.as_bytes();
        if index > 0
            && bytes[index - 1].is_ascii_digit()
            && bytes.get(index + 1).is_some_and(u8::is_ascii_digit)
        {
            hyphenated = format!("{}-{}", &rest[..index], &rest[index + 1..]);
            rest = &hyphenated;
        }
    }

    LIST_PRICES.iter().find(|(id, ..)| *id == rest)
}

fn is_ascii_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::{builtin_row, canonical_builtin_id, LIST_PRICES};

    #[test]
    fn canonical_id_strips_provider_decorations_and_rejects_aliases() {
        assert_eq!(
            canonical_builtin_id("claude-sonnet-4-6-20260217"),
            Some("claude-sonnet-4-6")
        );
        assert_eq!(
            canonical_builtin_id("us.anthropic.claude-sonnet-4-6-20260217-v1:0"),
            Some("claude-sonnet-4-6")
        );
        assert_eq!(
            canonical_builtin_id("claude-opus-4-5@20251101"),
            Some("claude-opus-4-5")
        );
        assert_eq!(
            canonical_builtin_id("CLAUDE-Opus-4-1"),
            Some("claude-opus-4-1")
        );
        assert_eq!(canonical_builtin_id("my-sonnet-alias"), None);
        assert_eq!(canonical_builtin_id(""), None);
    }

    /// Claude Code appends `[1m]` to the client model id as a context-window
    /// hint. Routing strips it before matching; pricing must too, or every
    /// request made with the documented `[1m]` lever prices at nothing.
    #[test]
    fn canonical_id_strips_the_context_window_hint() {
        assert_eq!(
            canonical_builtin_id("claude-opus-5[1m]"),
            Some("claude-opus-5")
        );
        assert_eq!(
            canonical_builtin_id("claude-sonnet-4-6-20260217[1M]"),
            Some("claude-sonnet-4-6")
        );
    }

    /// AWS region labels may be hyphenated. Accepting only `[a-z]` segments left
    /// GovCloud cross-region inference-profile ids unpriceable.
    #[test]
    fn canonical_id_strips_hyphenated_region_prefixes() {
        assert_eq!(
            canonical_builtin_id("us-gov.anthropic.claude-sonnet-4-6-v1:0"),
            Some("claude-sonnet-4-6")
        );
        // A bare word ending in `anthropic.` is still not a region prefix.
        assert_eq!(canonical_builtin_id("myanthropic.claude-opus-5"), None);
    }

    /// OpenRouter and the Vercel AI Gateway are documented with
    /// `anthropic/claude-opus-4.8` (README.md, docs/running.md): a namespace
    /// prefix plus a dotted version. Both must normalize, or every override row
    /// and list price for those upstreams misses.
    #[test]
    fn canonical_id_normalizes_the_openrouter_and_vercel_namespace() {
        assert_eq!(
            canonical_builtin_id("anthropic/claude-opus-4.8"),
            Some("claude-opus-4-8")
        );
        assert_eq!(
            canonical_builtin_id("anthropic/claude-sonnet-4.6"),
            Some("claude-sonnet-4-6")
        );
        // A floating alias names no version, so it stays unpriceable rather
        // than resolving to whichever model is current.
        assert_eq!(
            canonical_builtin_id("~anthropic/claude-sonnet-latest"),
            None
        );
    }

    /// Cache reads are not a fixed share of the input price: 0.1x on most
    /// models, 0.05x on Opus and Sonnet 5.5 and 5.6, 0.025x on Fable and Mythos
    /// 5.1 and 5.2. Copying a neighbouring row therefore gives a wrong price.
    #[test]
    fn newer_models_carry_their_own_list_prices() {
        for (model, rates) in [
            ("claude-opus-5-6", (4.0, 20.0, 0.2, 5.0)),
            ("claude-opus-5-5", (4.0, 20.0, 0.2, 5.0)),
            ("claude-sonnet-5-6", (2.0, 10.0, 0.1, 2.5)),
            ("claude-sonnet-5-5", (2.0, 10.0, 0.1, 2.5)),
            ("claude-haiku-5-5", (0.5, 2.5, 0.05, 0.625)),
            ("claude-fable-5-2", (8.0, 40.0, 0.2, 10.0)),
            ("claude-mythos-5-2", (8.0, 40.0, 0.2, 10.0)),
            ("claude-fable-5-1", (10.0, 50.0, 0.25, 12.5)),
            ("claude-mythos-5-1", (10.0, 50.0, 0.25, 12.5)),
        ] {
            let (id, input, output, cache_read, cache_write) =
                *builtin_row(model).unwrap_or_else(|| panic!("{model} has no list price"));
            assert_eq!(id, model);
            assert_eq!((input, output, cache_read, cache_write), rates, "{model}");
        }
    }

    /// A duplicated id would make the first row silently shadow the second, and
    /// a non-positive rate would price requests at zero.
    #[test]
    fn list_prices_are_unique_and_positive() {
        let mut ids = LIST_PRICES.iter().map(|(id, ..)| *id).collect::<Vec<_>>();
        ids.sort_unstable();
        let count = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), count, "duplicate id in LIST_PRICES");

        for (id, input, output, cache_read, cache_write) in LIST_PRICES {
            for rate in [input, output, cache_read, cache_write] {
                assert!(rate.is_finite() && *rate > 0.0, "{id} has rate {rate}");
            }
        }
    }
}
