//! i18n (internationalization) built-in class for Soli.
//!
//! Provides the I18n class with static methods for internationalization:
//! - locale management
//! - string translation
//! - pluralization
//! - number, currency, and date formatting

pub mod helpers;

use crate::interpreter::call_shape::CallShape;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{Class, HashKey, HashPairs, NativeFunction, StrKey, Value};

// Per-thread cache of fully-built translation tables, keyed by locale.
//
// App-level i18n (e.g. Bonfire's `app/helpers/locale_<code>.sl`) returns each
// locale's table as a hash *literal* from a Soli helper function, so every
// `tr()` call rebuilds a multi-thousand-entry hash from scratch. On a page
// with hundreds-to-thousands of `tr()` calls that table rebuild dominates the
// render. View helpers run in an isolated, per-thread environment (only
// builtins + sibling helper fns are in scope — no classes, no module state),
// so the app cannot memoize this itself; these two builtins give it a place to
// stash the built table. `Value` is `!Send` (Rc-backed), so the cache is
// thread-local — it lives exactly as long as the per-thread helper env and is
// built at most once per locale per worker thread. Cloning a cached
// `Value::Hash` is an `Rc` bump, so reads are O(1) — which also means every
// reader shares the same interior `RefCell`; treat a cached table as
// read-only (mutating it would leak into later readers on the same thread).
// The cache is unbounded by design: the intended caller stashes a handful of
// locale tables, so there is no eviction. Don't drive it with unbounded
// distinct keys.
//
// Each entry also records whether the table is a legacy flat one (every key
// dotted, see `has_dotted_locale_keys`), worked out once when it is cached:
// `tr(key)` helpers hand the cached table to `I18n.translate` on every call,
// and scanning thousands of keys per call to classify it again cost more than
// the lookup.
thread_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    static TABLE_CACHE: RefCell<HashMap<String, CachedTable>> = RefCell::new(HashMap::new());
}

struct CachedTable {
    table: Value,
    all_dotted: bool,
}

/// Drop the per-thread translation-table cache. Called on helper hot-reload so
/// edits to `app/helpers/locale_*.sl` take effect without restarting `--dev`.
pub fn clear_table_cache() {
    TABLE_CACHE.with(|cache| cache.borrow_mut().clear());
}

fn get_locale() -> String {
    helpers::get_locale()
}

fn set_locale(locale: String) {
    helpers::set_locale(&locale);
}

/// Convert a values hash into a flat `[(name, displayed_value)]` slice for
/// `helpers::interpolate`. Non-string keys are skipped.
fn values_to_strings(hash: &HashPairs) -> Vec<(String, String)> {
    hash.iter()
        .filter_map(|(k, v)| match k {
            HashKey::String(s) => Some((s.to_string(), format!("{}", v))),
            _ => None,
        })
        .collect()
}

/// Heuristic: does this hash look like a legacy flat translations table
/// (every string key contains a dot, e.g. `"en.greeting"`)? Used to
/// disambiguate the back-compat 3rd-arg path from interpolation values.
fn has_dotted_locale_keys(hash: &HashPairs) -> bool {
    if hash.is_empty() {
        return false;
    }
    hash.iter().all(|(k, _)| match k {
        HashKey::String(s) => s.contains('.'),
        _ => false,
    })
}

/// Look up a key in a legacy flat translations hash (`{"en.greeting": "Hi"}`).
/// Tries `<locale>.<key>` then `<default locale>.<key>`.
fn legacy_lookup(translations: &HashPairs, locale: &str, key: &str) -> Option<String> {
    let primary = format!("{}.{}", locale, key);
    if let Some(v) = find_string(translations, &primary) {
        return Some(v);
    }
    let default = helpers::default_locale();
    if locale != default {
        let fallback = format!("{}.{}", default, key);
        return find_string(translations, &fallback);
    }
    None
}

/// The legacy flat-hash twin of [`helpers::lookup_plural`]: same CLDR
/// categories, same `_zero` courtesy, same fallback to the default locale.
fn legacy_lookup_plural(
    translations: &HashPairs,
    locale: &str,
    key: &str,
    n: i64,
) -> Option<String> {
    let in_locale = |loc: &str| -> Option<String> {
        let category = helpers::plural_category(loc, n);
        if n == 0 {
            if let Some(v) = find_string(translations, &format!("{}.{}_zero", loc, key)) {
                return Some(v);
            }
        }
        find_string(
            translations,
            &format!("{}.{}{}", loc, key, category.suffix()),
        )
        .or_else(|| find_string(translations, &format!("{}.{}_other", loc, key)))
    };
    if let Some(v) = in_locale(locale) {
        return Some(v);
    }
    let default = helpers::default_locale();
    if locale != default {
        return in_locale(&default);
    }
    None
}

fn find_string(hash: &HashPairs, key: &str) -> Option<String> {
    match hash.get(&StrKey(key)) {
        Some(Value::String(out)) => Some(out.to_string()),
        _ => None,
    }
}

/// The trailing hash of `I18n.translate` / `I18n.plural`, read in place: a
/// legacy flat translations table, or interpolation values. It used to be
/// copied whole on every call — with an app's table of thousands of entries
/// passed to every `tr()`, the copy and its drop were most of a page's CPU.
enum TrailingHash {
    Legacy(Rc<RefCell<HashPairs>>),
    Values(Rc<RefCell<HashPairs>>),
}

fn classify_trailing_hash(hash: &Rc<RefCell<HashPairs>>) -> TrailingHash {
    // A table from `I18n.cache_table` was classified when it was cached.
    let cached = TABLE_CACHE.with(|cache| {
        cache
            .borrow()
            .values()
            .find_map(|entry| match &entry.table {
                Value::Hash(table) if Rc::ptr_eq(table, hash) => Some(entry.all_dotted),
                _ => None,
            })
    });
    let all_dotted = cached.unwrap_or_else(|| has_dotted_locale_keys(&hash.borrow()));
    if all_dotted {
        TrailingHash::Legacy(hash.clone())
    } else {
        TrailingHash::Values(hash.clone())
    }
}

/// Register the I18n class in the given environment.
pub fn register_i18n_class(env: &mut Environment) {
    let mut i18n_static_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();

    // I18n.locale() - Get current locale
    i18n_static_methods.insert(
        "locale".to_string(),
        Rc::new(NativeFunction::new("I18n.locale", Some(0), |_args| {
            Ok(Value::String(get_locale().into()))
        })),
    );

    // I18n.set_locale(locale) - Set current locale
    i18n_static_methods.insert(
        "set_locale".to_string(),
        Rc::new(NativeFunction::new(
            "I18n.set_locale",
            Some(1),
            |args| match &args[0] {
                Value::String(locale) => {
                    set_locale(locale.clone().to_string());
                    Ok(Value::String(locale.clone()))
                }
                other => Err(format!(
                    "I18n.set_locale expects a string, got {}",
                    other.type_name()
                )),
            },
        )),
    );

    // I18n.set_default_locale(locale) — the locale a request starts from and
    // a lookup falls back to. Process-wide, unlike `set_locale`, which is
    // this request's.
    i18n_static_methods.insert(
        "set_default_locale".to_string(),
        Rc::new(NativeFunction::new(
            "I18n.set_default_locale",
            Some(1),
            |args| match &args[0] {
                Value::String(locale) => {
                    helpers::set_default_locale(locale);
                    Ok(Value::String(locale.clone()))
                }
                other => Err(format!(
                    "I18n.set_default_locale expects a string, got {}",
                    other.type_name()
                )),
            },
        )),
    );

    // I18n.set_fallbacks({"ca": ["es"], "pt-BR": "pt"}) — the locales tried
    // right after each one, before its base language, the default locale and
    // English. Per application; replaces what was declared before.
    i18n_static_methods.insert(
        "set_fallbacks".to_string(),
        Rc::new(NativeFunction::new("I18n.set_fallbacks", Some(1), |args| {
            let Value::Hash(hash) = &args[0] else {
                return Err(format!(
                    "I18n.set_fallbacks expects a hash of locale => fallbacks, got {}",
                    args[0].type_name()
                ));
            };
            let mut declared: HashMap<String, Vec<String>> = HashMap::new();
            for (key, value) in hash.borrow().iter() {
                let locale = match key {
                    HashKey::String(s) | HashKey::Symbol(s) => s.to_string(),
                    _ => return Err("I18n.set_fallbacks: locale names must be strings".into()),
                };
                let list = match value {
                    Value::String(s) | Value::Symbol(s) => vec![s.to_string()],
                    Value::Array(items) => items
                        .borrow()
                        .iter()
                        .map(|item| match item {
                            Value::String(s) | Value::Symbol(s) => Ok(s.to_string()),
                            other => Err(format!(
                                "I18n.set_fallbacks: \"{locale}\" lists a {}, not a locale",
                                other.type_name()
                            )),
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                    other => {
                        return Err(format!(
                            "I18n.set_fallbacks: \"{locale}\" expects a locale or a list, got {}",
                            other.type_name()
                        ))
                    }
                };
                declared.insert(locale, list);
            }
            helpers::set_fallbacks(declared);
            Ok(args[0].clone())
        })),
    );

    // I18n.fallbacks() — what set_fallbacks declared.
    i18n_static_methods.insert(
        "fallbacks".to_string(),
        Rc::new(NativeFunction::new("I18n.fallbacks", Some(0), |_| {
            let mut pairs = HashPairs::default();
            let mut declared: Vec<(String, Vec<String>)> =
                helpers::fallbacks().into_iter().collect();
            declared.sort();
            for (locale, list) in declared {
                pairs.insert(
                    HashKey::String(locale.into()),
                    Value::Array(Rc::new(std::cell::RefCell::new(
                        list.into_iter().map(|l| Value::String(l.into())).collect(),
                    ))),
                );
            }
            Ok(Value::Hash(Rc::new(std::cell::RefCell::new(pairs))))
        })),
    );

    // I18n.locale_chain(locale?) — the locales a lookup tries, in order.
    i18n_static_methods.insert(
        "locale_chain".to_string(),
        Rc::new(NativeFunction::checked(
            "I18n.locale_chain",
            CallShape::up_to(1),
            |args| {
                let locale = match args.first() {
                    None | Some(Value::Null) => get_locale(),
                    Some(Value::String(s)) => s.to_string(),
                    Some(other) => {
                        return Err(format!(
                            "I18n.locale_chain expects a locale string, got {}",
                            other.type_name()
                        ))
                    }
                };
                Ok(Value::Array(Rc::new(std::cell::RefCell::new(
                    helpers::locale_chain(&locale)
                        .into_iter()
                        .map(|l| Value::String(l.into()))
                        .collect(),
                ))))
            },
        )),
    );

    // I18n.default_locale() - The fallback locale.
    i18n_static_methods.insert(
        "default_locale".to_string(),
        Rc::new(NativeFunction::new("I18n.default_locale", Some(0), |_| {
            Ok(Value::String(helpers::default_locale().into()))
        })),
    );

    // I18n.translate(key, locale_or_values?, values?) - Translate a string.
    //
    // - 2nd arg String   → locale; current locale otherwise
    // - 2nd or 3rd Hash  → interpolation values (placeholders `{name}` in
    //                      translations are replaced by Display-stringified
    //                      values; unknown placeholders are left as-is)
    // - Legacy back-compat: a 3rd-arg Hash whose keys are all dotted (e.g.
    //   `"en.greeting"`) is consulted as a flat translations table when the
    //   auto-loaded `config/locales/*.yml` store yields no hit.
    i18n_static_methods.insert(
        "translate".to_string(),
        Rc::new(NativeFunction::checked(
            "I18n.translate",
            CallShape::up_to(3),
            |args| {
                if args.is_empty() {
                    return Err("I18n.translate expects a key string".to_string());
                }
                let key = match &args[0] {
                    Value::String(s) => s.clone(),
                    _ => return Err("I18n.translate expects a key string".to_string()),
                };

                let mut locale = get_locale();
                let mut values: Option<Rc<RefCell<HashPairs>>> = None;
                let mut legacy: Option<Rc<RefCell<HashPairs>>> = None;

                if args.len() > 1 {
                    match &args[1] {
                        Value::String(s) => locale = s.clone().to_string(),
                        Value::Null => {}
                        Value::Hash(h) => values = Some(h.clone()),
                        other => {
                            return Err(format!(
                        "I18n.translate second arg must be a locale string or values hash, got {}",
                        other.type_name()
                    ))
                        }
                    }
                }
                if args.len() > 2 {
                    match &args[2] {
                        Value::Null => {}
                        Value::Hash(h) => match classify_trailing_hash(h) {
                            TrailingHash::Legacy(table) => legacy = Some(table),
                            TrailingHash::Values(hash) => values = Some(hash),
                        },
                        other => {
                            return Err(format!(
                                "I18n.translate third arg must be a hash, got {}",
                                other.type_name()
                            ))
                        }
                    }
                }

                let raw = helpers::lookup_translation(&locale, &key)
                    .or_else(|| {
                        legacy
                            .as_ref()
                            .and_then(|t| legacy_lookup(&t.borrow(), &locale, &key))
                    })
                    .unwrap_or_else(|| key.clone().to_string());

                let interp = values
                    .as_ref()
                    .map(|v| values_to_strings(&v.borrow()))
                    .unwrap_or_default();
                // An `_html` key is meant to be rendered raw, so anything
                // interpolated into it has to be escaped here — otherwise the
                // translation is the injection point.
                let rendered = if helpers::key_promises_html(&key) {
                    helpers::interpolate_escaped(&raw, &interp)
                } else {
                    helpers::interpolate(&raw, &interp)
                };
                Ok(Value::String(rendered.into()))
            },
        )),
    );

    // I18n.plural(key, n, locale_or_values?, values?) - Pluralized translate.
    //
    // Resolves `<key>_zero` (n==0), `<key>_one` (n==1), or `<key>_other`
    // under the active locale tree. `count` is auto-injected into the
    // interpolation values if not explicitly provided, so messages can read
    // `"You have {count} items"`.
    i18n_static_methods.insert(
        "plural".to_string(),
        Rc::new(NativeFunction::checked(
            "I18n.plural",
            CallShape::up_to(4),
            |args| {
                if args.len() < 2 {
                    return Err("I18n.plural expects (key, n, ...)".to_string());
                }
                let key = match &args[0] {
                    Value::String(s) => s.clone(),
                    _ => return Err("I18n.plural expects a key string".to_string()),
                };
                let n = match &args[1] {
                    Value::Int(i) => *i,
                    Value::Float(f) => *f as i64,
                    _ => return Err("I18n.plural expects a number".to_string()),
                };

                let mut locale = get_locale();
                let mut values: Option<Rc<RefCell<HashPairs>>> = None;
                let mut legacy: Option<Rc<RefCell<HashPairs>>> = None;

                if args.len() > 2 {
                    match &args[2] {
                        Value::String(s) => locale = s.clone().to_string(),
                        Value::Null => {}
                        Value::Hash(h) => values = Some(h.clone()),
                        other => {
                            return Err(format!(
                            "I18n.plural third arg must be a locale string or values hash, got {}",
                            other.type_name()
                        ))
                        }
                    }
                }
                if args.len() > 3 {
                    match &args[3] {
                        Value::Null => {}
                        Value::Hash(h) => match classify_trailing_hash(h) {
                            TrailingHash::Legacy(table) => legacy = Some(table),
                            TrailingHash::Values(hash) => values = Some(hash),
                        },
                        other => {
                            return Err(format!(
                                "I18n.plural fourth arg must be a hash, got {}",
                                other.type_name()
                            ))
                        }
                    }
                }

                let raw = helpers::lookup_plural(&locale, &key, n)
                    .or_else(|| {
                        legacy
                            .as_ref()
                            .and_then(|t| legacy_lookup_plural(&t.borrow(), &locale, &key, n))
                    })
                    .unwrap_or_else(|| key.clone().to_string());

                let mut interp = values
                    .as_ref()
                    .map(|v| values_to_strings(&v.borrow()))
                    .unwrap_or_default();
                if !interp.iter().any(|(k, _)| k == "count") {
                    interp.push(("count".to_string(), n.to_string()));
                }
                let rendered = if helpers::key_promises_html(&key) {
                    helpers::interpolate_escaped(&raw, &interp)
                } else {
                    helpers::interpolate(&raw, &interp)
                };
                Ok(Value::String(rendered.into()))
            },
        )),
    );

    // I18n.format_number(n, locale?) - Format number with locale
    i18n_static_methods.insert(
        "format_number".to_string(),
        Rc::new(NativeFunction::checked(
            "I18n.format_number",
            CallShape::up_to(2),
            |args| {
                let n = match &args[0] {
                    Value::Int(i) => *i as f64,
                    Value::Float(f) => *f,
                    _ => return Err("I18n.format_number expects a number".to_string()),
                };

                let locale = if args.len() > 1 {
                    match &args[1] {
                        Value::String(s) => s.clone(),
                        Value::Null => get_locale().into(),
                        _ => {
                            return Err(
                                "I18n.format_number locale must be a string or null".to_string()
                            )
                        }
                    }
                } else {
                    get_locale().into()
                };

                // The application's `number.separator` / `number.delimiter` win
                // (a new locale, or another convention for a built-in one).
                let separator = helpers::locale_setting(&locale, "number.separator");
                let delimiter = helpers::locale_setting(&locale, "number.delimiter");
                if separator.is_some() || delimiter.is_some() {
                    let text = format!("{}", n);
                    let (int_part, frac_part) = match text.split_once('.') {
                        Some((i, f)) => (i.to_string(), Some(f.to_string())),
                        None => (text, None),
                    };
                    let int_part = match &delimiter {
                        Some(d) => helpers::group_digits(&int_part, d),
                        None => int_part,
                    };
                    let formatted = match frac_part {
                        Some(f) => format!("{int_part}{}{f}", separator.as_deref().unwrap_or(".")),
                        None => int_part,
                    };
                    return Ok(Value::String(formatted.into()));
                }

                let formatted = match locale.as_ref() {
                    "fr" | "de" | "es" | "it" => {
                        // Use comma as decimal separator
                        format!("{}", n).replace('.', ",")
                    }
                    _ => {
                        // Use dot as decimal separator (default for "en" and others)
                        format!("{}", n)
                    }
                };
                Ok(Value::String(formatted.into()))
            },
        )),
    );

    // I18n.format_currency(amount, currency, locale?) - Format currency
    i18n_static_methods.insert(
        "format_currency".to_string(),
        Rc::new(NativeFunction::checked(
            "I18n.format_currency",
            CallShape::up_to(3),
            |args| {
                let amount = match &args[0] {
                    Value::Int(i) => *i as f64,
                    Value::Float(f) => *f,
                    _ => return Err("I18n.format_currency expects a number".to_string()),
                };

                let currency = match &args[1] {
                    Value::String(s) => s.clone(),
                    _ => return Err("I18n.format_currency expects a currency code".to_string()),
                };

                let locale = if args.len() > 2 {
                    match &args[2] {
                        Value::String(s) => s.clone(),
                        Value::Null => get_locale().into(),
                        _ => {
                            return Err(
                                "I18n.format_currency locale must be a string or null".to_string()
                            )
                        }
                    }
                } else {
                    get_locale().into()
                };

                let symbol = match currency.as_ref() {
                    "USD" => "$",
                    "EUR" => "€",
                    "GBP" => "£",
                    "JPY" => "¥",
                    _ => &currency,
                };

                let (builtin_decimal, builtin_thousands, builtin_after) = match locale.as_ref() {
                    "fr" | "de" | "es" | "it" => (",", ".", true),
                    _ => (".", ",", false), // default for "en" and others
                };
                // The application's `number.currency.*`, then `number.*`, win.
                let setting = |key: &str| {
                    helpers::locale_setting(&locale, &format!("number.currency.{key}"))
                        .or_else(|| helpers::locale_setting(&locale, &format!("number.{key}")))
                };
                let decimal_owned = setting("separator");
                let thousands_owned = setting("delimiter");
                let currency_format = helpers::locale_setting(&locale, "number.currency.format");
                let decimal_sep = decimal_owned.as_deref().unwrap_or(builtin_decimal);
                let thousands_sep = thousands_owned.as_deref().unwrap_or(builtin_thousands);
                let symbol_after = builtin_after;

                // Round to total cents first so the integer and fractional parts
                // can't desync. Computing them independently caused a carry bug:
                // amount = 9.995 produced int_part=9 and frac_part=100 (rounded
                // up) → "9,100 €" instead of "10,00 €".
                let cents = (amount * 100.0).round() as i64;
                // The sign goes before the symbol: `-$9.50`.
                let sign = if cents < 0 { "-" } else { "" };
                let int_part = (cents / 100).abs();
                let frac_part = (cents % 100).abs();
                let int_str = int_part.to_string();
                let formatted_int: String = int_str
                    .chars()
                    .rev()
                    .collect::<Vec<_>>()
                    .chunks(3)
                    .map(|chunk| chunk.iter().collect::<String>())
                    .collect::<Vec<_>>()
                    .join(thousands_sep)
                    .chars()
                    .rev()
                    .collect();

                let number = if frac_part > 0 {
                    format!("{}{}{:02}", formatted_int, decimal_sep, frac_part)
                } else {
                    formatted_int
                };
                let result = if let Some(template) = currency_format {
                    // `"{amount} {unit}"`, `"{unit}{amount}"`, …
                    helpers::interpolate(
                        &template,
                        &[
                            ("amount".to_string(), number),
                            ("unit".to_string(), symbol.to_string()),
                        ],
                    )
                } else if symbol_after {
                    format!("{} {}", number, symbol)
                } else {
                    format!("{}{}", symbol, number)
                };
                Ok(Value::String(format!("{sign}{result}").into()))
            },
        )),
    );

    // I18n.format_date(ts, locale?) - Format date with locale
    i18n_static_methods.insert(
        "format_date".to_string(),
        Rc::new(NativeFunction::checked("I18n.format_date", CallShape::up_to(2), |args| {
            let ts = match &args[0] {
                Value::Int(n) => *n,
                _ => return Err("I18n.format_date requires a timestamp".to_string()),
            };

            let locale = if args.len() > 1 {
                match &args[1] {
                    Value::String(s) => s.clone(),
                    Value::Null => get_locale().into(),
                    _ => return Err("I18n.format_date locale must be a string or null".to_string()),
                }
            } else {
                get_locale().into()
            };

            let dt = match chrono::DateTime::from_timestamp(ts, 0) {
                Some(d) => d,
                None => return Err("Invalid timestamp".to_string()),
            };
            let local = dt.with_timezone(&chrono::Local);

            // The application's `date.format` (strftime: `"%d-%m-%Y"`) wins.
            if let Some(pattern) = helpers::locale_setting(&locale, "date.format") {
                use std::fmt::Write as _;
                let mut out = String::new();
                if write!(out, "{}", local.format(&pattern)).is_err() {
                    return Err(format!(
                        "I18n.format_date: date.format \"{pattern}\" of \"{locale}\" is not a valid pattern"
                    ));
                }
                return Ok(Value::String(out.into()));
            }

            use chrono::Datelike;
            let formatted = match locale.as_ref() {
                "fr" => format!(
                    "{:02}/{:02}/{:04}",
                    local.day(),
                    local.month(),
                    local.year()
                ),
                "en" => format!(
                    "{:02}/{:02}/{:04}",
                    local.month(),
                    local.day(),
                    local.year()
                ),
                "de" => format!(
                    "{:02}.{:02}.{:04}",
                    local.day(),
                    local.month(),
                    local.year()
                ),
                _ => format!(
                    "{:04}-{:02}-{:02}",
                    local.year(),
                    local.month(),
                    local.day()
                ),
            };
            Ok(Value::String(formatted.into()))
        })),
    );

    // I18n.cached_table(locale) - Return the cached translation table for
    // `locale`, or null if nothing has been cached yet on this thread. Lets
    // view helpers memoize an expensively-built locale hash across `tr()`
    // calls (see TABLE_CACHE above). The returned hash shares the cache's
    // interior cell — treat it as read-only.
    i18n_static_methods.insert(
        "cached_table".to_string(),
        Rc::new(NativeFunction::new("I18n.cached_table", Some(1), |args| {
            let locale = match &args[0] {
                Value::String(s) => s.to_string(),
                other => {
                    return Err(format!(
                        "I18n.cached_table expects a locale string, got {}",
                        other.type_name()
                    ))
                }
            };
            TABLE_CACHE.with(|cache| {
                Ok(cache
                    .borrow()
                    .get(&locale)
                    .map(|entry| entry.table.clone())
                    .unwrap_or(Value::Null))
            })
        })),
    );

    // I18n.cache_table(locale, table) - Stash `table` (a hash) as the cached
    // translation table for `locale` on this thread and return it, so the
    // caller can `return I18n.cache_table(locale, build())` in one line.
    i18n_static_methods.insert(
        "cache_table".to_string(),
        Rc::new(NativeFunction::new("I18n.cache_table", Some(2), |args| {
            let locale = match &args[0] {
                Value::String(s) => s.to_string(),
                other => {
                    return Err(format!(
                        "I18n.cache_table expects a locale string, got {}",
                        other.type_name()
                    ))
                }
            };
            let Value::Hash(hash) = &args[1] else {
                return Err(format!(
                    "I18n.cache_table expects a hash table, got {}",
                    args[1].type_name()
                ));
            };
            let all_dotted = has_dotted_locale_keys(&hash.borrow());
            let table = args[1].clone();
            TABLE_CACHE.with(|cache| {
                cache.borrow_mut().insert(
                    locale,
                    CachedTable {
                        table: table.clone(),
                        all_dotted,
                    },
                );
            });
            Ok(table)
        })),
    );

    // Create the I18n class
    let i18n_class = Class {
        name: "I18n".to_string(),
        superclass: None,
        methods: Rc::new(RefCell::new(HashMap::new())),
        static_methods: HashMap::new(),
        native_static_methods: i18n_static_methods,
        native_methods: HashMap::new(),
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        fields: HashMap::new(),
        constructor: None,
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    };

    env.define("I18n".to_string(), Value::Class(Rc::new(i18n_class)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::hash_from_pairs;

    // Pull a registered I18n static native fn so we can call it directly.
    fn static_fn(env: &Environment, name: &str) -> Rc<NativeFunction> {
        match env.get("I18n") {
            Some(Value::Class(class)) => class
                .native_static_methods
                .get(name)
                .unwrap_or_else(|| panic!("I18n.{name} not registered"))
                .clone(),
            other => panic!("expected I18n class, got {other:?}"),
        }
    }

    #[test]
    fn cache_round_trip_and_clear() {
        // Thread-local cache: start clean so we don't inherit another test's
        // entries on this worker thread.
        clear_table_cache();

        let mut env = Environment::new();
        register_i18n_class(&mut env);
        let cache_table = static_fn(&env, "cache_table");
        let cached_table = static_fn(&env, "cached_table");

        // Miss before anything is stored.
        assert!(matches!(
            (cached_table.func)(&[Value::String("zz-test".into())]).unwrap(),
            Value::Null
        ));

        // cache_table stores and echoes the table back.
        let table = hash_from_pairs(vec![("greeting", Value::String("hi".into()))]);
        let stored = (cache_table.func)(&[Value::String("zz-test".into()), table]).unwrap();
        assert!(matches!(stored, Value::Hash(_)));

        // cached_table now returns the same table; a different locale stays a miss.
        assert!(matches!(
            (cached_table.func)(&[Value::String("zz-test".into())]).unwrap(),
            Value::Hash(_)
        ));
        assert!(matches!(
            (cached_table.func)(&[Value::String("zz-other".into())]).unwrap(),
            Value::Null
        ));

        // Hot-reload contract: clearing empties the cache.
        clear_table_cache();
        assert!(matches!(
            (cached_table.func)(&[Value::String("zz-test".into())]).unwrap(),
            Value::Null
        ));
    }

    #[test]
    fn cache_table_rejects_bad_args() {
        let mut env = Environment::new();
        register_i18n_class(&mut env);
        let cache_table = static_fn(&env, "cache_table");
        let cached_table = static_fn(&env, "cached_table");

        // Non-string locale.
        assert!((cached_table.func)(&[Value::Int(1)]).is_err());
        // Non-hash table.
        let err = (cache_table.func)(&[
            Value::String("zz-test".into()),
            Value::String("not-a-hash".into()),
        ])
        .unwrap_err();
        assert!(err.contains("expects a hash table"), "got: {err}");
    }
}
