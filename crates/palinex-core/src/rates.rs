//! Model prices for recorded usage.
//!
//! The rules are ported from T3 Code (MIT, see NOTICE): LiteLLM's public price
//! list, matched by model name, with separate prices for long prompts and for
//! fast service. A model the list does not contain stays unpriced. A copy of
//! the list is built in. The newest of that copy, the one Palinex downloads
//! (see `price_list`) and the one T3 Code keeps is used.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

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
    version: &'static str,
}

struct Current {
    table: Arc<RateTable>,
    fetched_at_ms: i64,
}

static CURRENT: RwLock<Option<Current>> = RwLock::new(None);

/// 2026-12-22T08:45Z, when the built-in list was fetched.
const BUNDLED_AT_MS: i64 = 1_797_929_140_000;

/// The table in use.
pub fn table() -> Arc<RateTable> {
    with_current(|current| current.table.clone())
}

/// When the list in use was fetched.
pub fn list_time_ms() -> i64 {
    with_current(|current| current.fetched_at_ms)
}

fn with_current<T>(read: impl Fn(&Current) -> T) -> T {
    if let Some(current) = CURRENT.read().unwrap().as_ref() {
        return read(current);
    }
    read(CURRENT.write().unwrap().get_or_insert_with(load))
}

fn load() -> Current {
    let mut copies = Vec::new();
    if !cfg!(test) {
        copies.extend(crate::price_list::saved().map(|l| (l.fetched_at_ms, l.document)));
        copies.extend(t3_copy());
    }
    copies.retain(|(time, _)| *time > BUNDLED_AT_MS);
    copies.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    let newest = copies.into_iter().find_map(|(fetched_at_ms, document)| {
        Some(Current {
            table: Arc::new(RateTable::parse(&document)?),
            fetched_at_ms,
        })
    });
    newest.unwrap_or_else(|| Current {
        table: Arc::new(bundled()),
        fetched_at_ms: BUNDLED_AT_MS,
    })
}

fn bundled() -> RateTable {
    let bytes = zstd::decode_all(BUNDLED).expect("built-in price list");
    let document = serde_json::from_slice(&bytes).expect("built-in price list");
    RateTable::parse(&document).expect("built-in price list")
}

/// The list that T3 Code keeps up to date, with the time of its download.
fn t3_copy() -> Option<(i64, Value)> {
    let path = crate::discovery::home_dir()?.join(".t3/userdata/usage-model-rates.json");
    let mut file: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some((file.get("fetchedAtMs")?.as_i64()?, file["document"].take()))
}

/// Use a newly downloaded list. Returns whether any price changed.
pub fn replace(document: &Value, fetched_at_ms: i64) -> anyhow::Result<bool> {
    let new = RateTable::parse(document).unwrap_or(RateTable {
        rates: HashMap::new(),
        version: "",
    });
    let old = table();
    // Half a list means a broken file, not that the models are gone.
    if new.len() * 2 < old.len() {
        anyhow::bail!("the downloaded price list is incomplete");
    }
    let changed = new.version != old.version;
    *CURRENT.write().unwrap() = Some(Current {
        table: if changed { Arc::new(new) } else { old },
        fetched_at_ms,
    });
    Ok(changed)
}

#[cfg(test)]
pub fn version_of(document: &Value) -> Option<&'static str> {
    RateTable::parse(document).map(|t| t.version)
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
        // The number counts changes to the matching of names, so that stored
        // usage is priced again after one.
        let digest = Sha256::digest(format!("2 {rates:?}"));
        let version: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
        Some(Self {
            rates: rates.into_iter().collect(),
            // Stored with every price. A new list comes once a day at most, so
            // the few bytes are not worth a counter.
            version: Box::leak(version.into_boxed_str()),
        })
    }

    /// Changes when any price changes.
    pub fn version(&self) -> &'static str {
        self.version
    }

    /// Number of model names with a price.
    pub fn len(&self) -> usize {
        self.rates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Agents write model names in their own way. Try the spellings that stand
    /// for the same model at the same price: without the provider, with
    /// Claude's own word order, and without the effort level.
    fn lookup_variant(&self, model: &str) -> Option<&ModelRate> {
        // Models on the user's own computer have no list price.
        const LOCAL: [&str; 6] = [
            "ollama",
            "lmstudio",
            "lm-studio",
            "llamacpp",
            "vllm",
            "local",
        ];
        let name = normalize(model);
        let name = name.split('[').next().unwrap_or_default();
        if name.split('/').any(|part| LOCAL.contains(&part)) {
            return None;
        }
        let mut name = name.rsplit('/').next().unwrap_or_default().to_string();
        if let Some(rest) = name.strip_prefix("claude-") {
            // "claude-4.5-sonnet" is "claude-sonnet-4-5".
            let mut parts: Vec<&str> = rest.split(['-', '.']).collect();
            let digits = |p: &&str| p.len() < 3 && p.bytes().all(|b| b.is_ascii_digit());
            let version = parts.iter().take_while(|p| digits(p)).count();
            if version > 0 && version < parts.len() {
                parts[..=version].rotate_right(1);
            }
            name = format!("claude-{}", parts.join("-"));
        }
        if let Some(rate) = self.lookup(&name) {
            return Some(rate);
        }
        // Other makers use these words for the size of a model.
        if !["claude-", "gemini-", "gpt-"]
            .iter()
            .any(|m| name.starts_with(m))
        {
            return None;
        }
        let mut base = name.as_str();
        while let Some(shorter) = [
            "-thinking",
            "-minimal",
            "-low",
            "-medium",
            "-high",
            "-xhigh",
        ]
        .iter()
        .find_map(|effort| base.strip_suffix(effort))
        {
            base = shorter;
            if let Some(rate) = self.lookup(base) {
                return Some(rate);
            }
        }
        self.lookup(&format!("{base}-preview"))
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
            .or_else(|| self.lookup_variant(usage.model))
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
    fn agents_spell_the_same_model_in_different_ways() {
        let price = |n: f64| json!({"input_cost_per_token": n, "output_cost_per_token": n});
        let t = table(json!({
            "claude-sonnet-4-5": price(3e-6), "claude-opus-5": price(5e-6),
            "gemini/gemini-3.1-pro-preview": price(2e-6), "gpt-5-codex": price(1e-6),
            "moonshot/kimi-k2.6": price(4e-6), "mistral/mistral-5": price(9e-6),
            "x/llama-4": price(9e-6)
        }));
        for (model, expected) in [
            ("claude-sonnet-4.5", Some(3.0)),
            ("claude-4.5-sonnet", Some(3.0)),
            ("claude-4.5-sonnet-high-thinking", Some(3.0)),
            ("github-copilot/claude-sonnet-4.5", Some(3.0)),
            ("claude-5-opus", Some(5.0)),
            ("gpt-5-codex-xhigh", Some(1.0)),
            ("gemini-3.1-pro-low", Some(2.0)),
            ("moonshotai/kimi-k2.6", Some(4.0)),
            // A size, a new version, a local model and a router get no guess.
            ("mistral-5-medium", None),
            ("claude-sonnet-4.6", None),
            ("ollama/llama-4", None),
            ("default", None),
        ] {
            let cost = t.cost(&million(model));
            assert_eq!(cost.map(|c| (c * 1e6).round() / 1e6), expected, "{model}");
        }
    }

    #[test]
    fn a_broken_download_does_not_replace_the_list() {
        let before = super::table().version();
        assert!(replace(&json!({}), 1).is_err());
        assert!(replace(
            &json!({"m": {"input_cost_per_token": 1.0, "output_cost_per_token": 1.0}}),
            1
        )
        .is_err());
        assert_eq!(super::table().version(), before);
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
