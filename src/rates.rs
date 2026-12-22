//! Model prices for recorded usage.
//!
//! The rules are ported from T3 Code (MIT, see NOTICE): LiteLLM's public price
//! list, matched by model name, with separate prices for long prompts and for
//! fast service. A model the list does not contain stays unpriced. A copy of
//! the list is built in; when T3 Code is installed, its daily copy is used.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use serde_json::{Map, Value};

static BUNDLED: &[u8] = include_bytes!("../assets/model-rates.json.zst");

#[derive(Debug, Clone, Copy, PartialEq)]
struct TokenRates {
    input: f64,
    output: f64,
    /// `None` when the list has no cache price; the input price is used then.
    cache_read: Option<f64>,
    cache_write: f64,
    cache_write_1h: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SpeedRates {
    standard: TokenRates,
    fast: Option<TokenRates>,
    ultrafast: Option<TokenRates>,
}

#[derive(Debug, Clone, PartialEq)]
struct ModelRate {
    base: SpeedRates,
    /// Prompt size above which every token of the request costs this rate.
    /// Largest threshold first.
    tiers: Vec<(i64, SpeedRates)>,
}

/// One request, or a group of requests that cannot be separated.
#[derive(Debug, Clone, Copy, Default)]
pub struct Usage<'a> {
    pub model: &'a str,
    /// Name to look up first, when the recorded one is a variant of it.
    pub rate_model: Option<&'a str>,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    /// Part of `cache_write` stored for one hour.
    pub cache_write_1h: i64,
    /// `fast` or `ultrafast`; anything else is standard.
    pub speed: Option<&'a str>,
    /// Cost the agent itself recorded. It wins over the price list.
    pub reported_cost: Option<f64>,
}

pub struct RateTable {
    rates: HashMap<String, ModelRate>,
    version: String,
}

/// The table used by this process.
pub fn table() -> &'static RateTable {
    static TABLE: OnceLock<RateTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        let bundled = zstd::decode_all(BUNDLED).expect("built-in price list");
        let bundled = serde_json::from_slice(&bundled).expect("built-in price list");
        local_copy()
            .and_then(|document| RateTable::parse(&document))
            .or_else(|| RateTable::parse(&bundled))
            .expect("built-in price list")
    })
}

/// The list T3 Code keeps up to date, if it is newer than the built-in one.
fn local_copy() -> Option<Value> {
    // 2026-12-22T08:45Z, when the built-in list was fetched.
    const BUNDLED_AT_MS: i64 = 1_797_929_140_000;
    if cfg!(test) {
        return None;
    }
    let path = crate::discovery::home_dir()?.join(".t3/userdata/usage-model-rates.json");
    let mut file: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (file.get("fetchedAtMs")?.as_i64()? > BUNDLED_AT_MS).then(|| file["document"].take())
}

fn number(entry: &Map<String, Value>, key: &str) -> Option<f64> {
    entry
        .get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
}

fn read_rates(
    entry: &Map<String, Value>,
    suffix: &str,
    standard: Option<&TokenRates>,
    output_fallback: Option<f64>,
) -> Option<TokenRates> {
    let field = |name: &str| number(entry, &format!("{name}{suffix}"));
    let input = field("input_cost_per_token")?;
    let output = field("output_cost_per_token").or(output_fallback)?;
    // A field missing from a tier keeps its ratio to the input price.
    let scaled = |base: fn(&TokenRates) -> Option<f64>| {
        standard
            .filter(|s| s.input > 0.0)
            .and_then(|s| base(s).map(|rate| rate / s.input * input))
    };
    let cache_write = field("cache_creation_input_token_cost")
        .or_else(|| scaled(|s| Some(s.cache_write)))
        .unwrap_or(input);
    Some(TokenRates {
        input,
        output,
        cache_read: field("cache_read_input_token_cost").or_else(|| scaled(|s| s.cache_read)),
        cache_write,
        cache_write_1h: field("cache_creation_input_token_cost_above_1hr")
            .or_else(|| scaled(|s| Some(s.cache_write_1h)))
            .unwrap_or(cache_write),
    })
}

fn read_speeds(entry: &Map<String, Value>, standard: TokenRates, suffix: &str) -> SpeedRates {
    let multiple = number(entry, "fast")
        .or_else(|| {
            entry
                .get("provider_specific_entry")?
                .get("fast")
                .and_then(Value::as_f64)
        })
        .filter(|m| *m > 0.0);
    let fast = match multiple {
        Some(m) => Some(TokenRates {
            input: standard.input * m,
            output: standard.output * m,
            cache_read: standard.cache_read.map(|rate| rate * m),
            cache_write: standard.cache_write * m,
            cache_write_1h: standard.cache_write_1h * m,
        }),
        None => read_rates(entry, &format!("{suffix}_priority"), Some(&standard), None),
    };
    SpeedRates {
        standard,
        fast,
        ultrafast: read_rates(entry, &format!("{suffix}_ultrafast"), Some(&standard), None),
    }
}

fn read_tiers(entry: &Map<String, Value>, base: TokenRates) -> Vec<(i64, SpeedRates)> {
    let mut thresholds: Vec<i64> = entry
        .keys()
        .filter_map(|key| {
            let rest = key.strip_prefix("input_cost_per_token_above_")?;
            let (size, rest) = rest.split_once("k_tokens")?;
            ["", "_priority", "_ultrafast"]
                .contains(&rest)
                .then(|| size.parse().ok())?
        })
        .collect();
    thresholds.sort_unstable_by(|a, b| b.cmp(a));
    thresholds.dedup();
    thresholds
        .into_iter()
        .map(|size| {
            let suffix = format!("_above_{size}k_tokens");
            let standard =
                read_rates(entry, &suffix, Some(&base), Some(base.output)).unwrap_or(base);
            (size * 1_000, read_speeds(entry, standard, &suffix))
        })
        .collect()
}

fn merge_rates(a: TokenRates, b: TokenRates) -> Option<TokenRates> {
    let same = a.input == b.input
        && a.output == b.output
        && a.cache_read.unwrap_or(a.input) == b.cache_read.unwrap_or(b.input)
        && a.cache_write == b.cache_write
        && a.cache_write_1h == b.cache_write_1h;
    same.then_some(TokenRates {
        cache_read: a.cache_read.and(b.cache_read),
        ..a
    })
}

/// Resellers often leave out speeds, so a missing one is taken from the other.
/// The outer `None` is a conflict.
fn merge_optional(a: Option<TokenRates>, b: Option<TokenRates>) -> Option<Option<TokenRates>> {
    match (a, b) {
        (Some(a), Some(b)) => merge_rates(a, b).map(Some),
        (a, b) => Some(a.or(b)),
    }
}

fn merge_speeds(a: SpeedRates, b: SpeedRates) -> Option<SpeedRates> {
    Some(SpeedRates {
        standard: merge_rates(a.standard, b.standard)?,
        fast: merge_optional(a.fast, b.fast)?,
        ultrafast: merge_optional(a.ultrafast, b.ultrafast)?,
    })
}

fn merge_models(a: &ModelRate, b: &ModelRate) -> Option<ModelRate> {
    let base = merge_speeds(a.base, b.base)?;
    let tiers = if a.tiers.is_empty() {
        b.tiers.clone()
    } else if b.tiers.is_empty() {
        a.tiers.clone()
    } else if a.tiers.len() != b.tiers.len() {
        return None;
    } else {
        a.tiers
            .iter()
            .zip(&b.tiers)
            .map(|(x, y)| (x.0 == y.0).then(|| Some((x.0, merge_speeds(x.1, y.1)?)))?)
            .collect::<Option<_>>()?
    };
    Some(ModelRate { base, tiers })
}

/// Prefixes of the model makers' own APIs. Their price wins over a reseller's
/// when a log names the model without a provider.
const FIRST_PARTY: [&str; 10] = [
    "anthropic",
    "deepseek",
    "gemini",
    "meta",
    "minimax",
    "mistral",
    "moonshot",
    "openai",
    "xai",
    "zai",
];

/// Let `provider/model` entries answer for the bare model name, unless
/// resellers disagree about the price.
fn add_bare_names(rates: &mut BTreeMap<String, ModelRate>) {
    let mut found: BTreeMap<String, (Option<ModelRate>, bool)> = BTreeMap::new();
    for (key, rate) in rates.iter() {
        let provider = key.split_once('/').map(|(provider, _)| provider);
        let bare = match provider {
            Some(_) => key.rsplit('/').next().unwrap_or_default(),
            None => key.strip_prefix("anthropic.").unwrap_or(key),
        };
        if bare.is_empty() || bare == key || rates.contains_key(bare) {
            continue;
        }
        let first_party = provider.is_some_and(|p| FIRST_PARTY.contains(&p));
        match found.get_mut(bare) {
            None => {
                found.insert(bare.to_string(), (Some(rate.clone()), first_party));
            }
            Some(held) if first_party && !held.1 => *held = (Some(rate.clone()), true),
            Some(held) if first_party == held.1 => {
                held.0 = held.0.as_ref().and_then(|h| merge_models(h, rate));
            }
            Some(_) => {}
        }
    }
    for (name, (rate, _)) in found {
        if let Some(rate) = rate {
            rates.insert(name, rate);
        }
    }
}

fn normalize(model: &str) -> String {
    model.trim().to_lowercase()
}

impl RateTable {
    fn parse(document: &Value) -> Option<Self> {
        let document = document.as_object()?;
        let mut rates = BTreeMap::new();
        let mut aliases = BTreeMap::new();
        for (name, entry) in document {
            let (key, Some(entry)) = (normalize(name), entry.as_object()) else {
                continue;
            };
            if key.is_empty() {
                continue;
            }
            if let Some(standard) = read_rates(entry, "", None, None) {
                let rate = ModelRate {
                    base: read_speeds(entry, standard, ""),
                    tiers: read_tiers(entry, standard),
                };
                rates.insert(key, rate);
            } else if let Some(target) = entry.get("alias_of").and_then(Value::as_str) {
                aliases.insert(key, normalize(target));
            }
        }
        if rates.is_empty() {
            return None;
        }
        add_bare_names(&mut rates);
        let mut resolved = Vec::new();
        for (key, first) in &aliases {
            let mut next = Some(first);
            for _ in 0..=aliases.len() {
                let Some(target) = next else { break };
                if let Some(rate) = rates.get(target) {
                    resolved.push((key.clone(), rate.clone()));
                    break;
                }
                next = aliases.get(target);
            }
        }
        for (key, rate) in resolved {
            rates.entry(key).or_insert(rate);
        }
        add_bare_names(&mut rates);

        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(format!("{rates:?}"));
        let version = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
        Some(Self {
            rates: rates.into_iter().collect(),
            version,
        })
    }

    /// Changes when any price changes.
    pub fn version(&self) -> &str {
        &self.version
    }

    fn lookup(&self, model: &str) -> Option<&ModelRate> {
        let key = normalize(model);
        // `claude-opus-5-5[1m]` costs the same as the plain name.
        let key = key.split('[').next().unwrap_or_default();
        let bare = key.rsplit('/').next().unwrap_or_default();
        if [
            "",
            "<synthetic>",
            "synthetic",
            "opus",
            "sonnet",
            "haiku",
            "fable",
        ]
        .contains(&bare)
        {
            return None;
        }
        self.rates.get(key)
    }

    /// Cost in US dollars. `None` when the model has no known price and the
    /// agent recorded no cost.
    pub fn cost(&self, usage: &Usage) -> Option<f64> {
        if let Some(cost) = usage.reported_cost.filter(|c| c.is_finite() && *c >= 0.0) {
            return Some(cost);
        }
        let Some(rate) = usage
            .rate_model
            .and_then(|model| self.lookup(model))
            .or_else(|| self.lookup(usage.model))
        else {
            let name = normalize(usage.model);
            let free = name.ends_with(":free") || name.ends_with("-free");
            return free.then_some(0.0);
        };
        let prompt = usage.input + usage.cache_read + usage.cache_write;
        let tier = rate
            .tiers
            .iter()
            .find(|(size, _)| prompt > *size)
            .map(|(_, speeds)| speeds);
        let pick = |speed: fn(&SpeedRates) -> Option<TokenRates>| {
            tier.and_then(speed).or_else(|| speed(&rate.base))
        };
        let special = match usage.speed {
            Some("fast") => pick(|s| s.fast),
            Some("ultrafast") => pick(|s| s.ultrafast),
            _ => None,
        };
        let rates = special.unwrap_or(tier.unwrap_or(&rate.base).standard);
        let one_hour = usage.cache_write_1h.min(usage.cache_write);
        Some(
            usage.input as f64 * rates.input
                + usage.cache_read as f64 * rates.cache_read.unwrap_or(rates.input)
                + (usage.cache_write - one_hour) as f64 * rates.cache_write
                + one_hour as f64 * rates.cache_write_1h
                + usage.output as f64 * rates.output,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn table(document: Value) -> RateTable {
        RateTable::parse(&document).unwrap()
    }

    fn million(model: &str) -> Usage<'_> {
        Usage {
            model,
            input: 1_000_000,
            ..Default::default()
        }
    }

    #[test]
    fn long_prompts_and_fast_service_use_their_own_prices() {
        let t = table(json!({"m": {
            "input_cost_per_token": 1e-6, "output_cost_per_token": 5e-6,
            "cache_read_input_token_cost": 1e-7,
            "input_cost_per_token_above_200k_tokens": 2e-6,
            "fast": 3.0
        }}));
        let usage = |input, speed| Usage {
            model: "M[1m]",
            input,
            output: 1_000,
            cache_read: 100_000,
            speed,
            ..Default::default()
        };
        let close = |a: Option<f64>, b: f64| assert!((a.unwrap() - b).abs() < 1e-12, "{a:?} {b}");
        close(t.cost(&usage(100_000, None)), 0.1 + 0.005 + 0.01);
        // The whole request costs the higher price, cached part included.
        close(t.cost(&usage(100_001, None)), 0.200_002 + 0.005 + 0.02);
        close(
            t.cost(&usage(100_000, Some("fast"))),
            3.0 * (0.1 + 0.005 + 0.01),
        );
    }

    #[test]
    fn bare_names_prefer_the_maker_and_reject_disagreeing_resellers() {
        let price = |n: f64| json!({"input_cost_per_token": n, "output_cost_per_token": n});
        let t = table(json!({
            "reseller/a": price(9e-6), "deepseek/a": price(1e-6),
            "x/b": price(1e-6), "y/b": price(2e-6),
            "x/c": price(1e-6), "y/c": price(1e-6),
            "d": {"alias_of": "x/c"}
        }));
        assert!((t.cost(&million("a")).unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(t.cost(&million("b")), None);
        assert!((t.cost(&million("c")).unwrap() - 1.0).abs() < 1e-9);
        assert!((t.cost(&million("d")).unwrap() - 1.0).abs() < 1e-9);
        let reported = Usage {
            reported_cost: Some(0.5),
            ..million("b")
        };
        assert_eq!(t.cost(&reported), Some(0.5));
        assert_eq!(t.cost(&million("opus")), None);
    }

    #[test]
    fn built_in_list_has_current_models() {
        for (model, per_million) in [
            ("claude-opus-5-5", 4.0),
            ("claude-opus-5-6", 4.0),
            ("claude-sonnet-5-6", 2.0),
            ("claude-fable-5-2", 8.0),
            ("gemini-4-neon", 3.0),
        ] {
            // Small enough to stay below the long-prompt prices.
            let usage = Usage {
                model,
                input: 1_000,
                ..Default::default()
            };
            let cost = super::table().cost(&usage).unwrap();
            assert!(
                (cost * 1_000.0 - per_million).abs() < 1e-9,
                "{model}: {cost}"
            );
        }
    }
}
