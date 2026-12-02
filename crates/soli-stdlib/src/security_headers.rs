use soli_core::interpreter::environment::Environment;
use soli_core::interpreter::value::{HashKey, HashPairs, NativeFunction, Value};
use soli_ctx::tenant::TenantValue;
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

/// The headers this application sends, and whether it sends them.
///
/// Per application, not per process: a CSP, an HSTS policy and a frame policy
/// belong to one app's threat model. Shared, `set_csp(...)` in one would
/// rewrite the other's policy, and `disable_security_headers()` in one would
/// strip the baseline from both.
static SECURITY_HEADERS_CONFIG: TenantValue<SecurityHeadersConfig> =
    TenantValue::new(SecurityHeadersConfig::default);

/// SEC-056: default to ON. New projects previously had to call
/// `enable_security_headers()` explicitly to get any baseline hardening;
/// that's the wrong default for a web framework. Dev mode flips this back off
/// at boot in `serve_folder_with_options_and_workers`.
static SECURITY_HEADERS_ENABLED: TenantValue<bool> = TenantValue::new(|| true);

/// Global version counter incremented on every config change.
/// Thread-local caches compare against this to detect staleness.
static SECURITY_HEADERS_VERSION: AtomicU64 = AtomicU64::new(0);

// Thread-local cache of built security headers to avoid RwLock reads per request.
//
// The seed version is `u64::MAX`, NOT `0`: the global counter starts at 0 and
// only ever increments, so a `0` seed makes the empty cache look *valid* on a
// fresh thread and `get_security_headers()` returns nothing forever unless the
// app happens to call a `secure_headers_*` builtin. That silently dropped the
// SEC-056 baseline (`X-Frame-Options`, `X-Content-Type-Options`) from every
// default-configured production app.
thread_local! {
    static CACHED_SECURITY_HEADERS: RefCell<(u64, Vec<(String, String)>)> =
        const { RefCell::new((u64::MAX, Vec::new())) };
}

/// Bump the global version to invalidate all thread-local caches.
fn invalidate_security_headers_cache() {
    SECURITY_HEADERS_VERSION.fetch_add(1, Ordering::Release);
}

#[derive(Clone, Default)]
struct SecurityHeadersConfig {
    csp: Option<String>,
    csp_report_only: Option<String>,
    hsts: Option<HstsConfig>,
    x_frame_options: Option<String>,
    x_content_type_options: bool,
    xss_protection: Option<String>,
    referrer_policy: Option<String>,
    permissions_policy: Option<String>,
    cross_origin_embedder_policy: Option<String>,
    cross_origin_opener_policy: Option<String>,
    cross_origin_resource_policy: Option<String>,
}

#[derive(Clone)]
struct HstsConfig {
    max_age: u64,
    include_subdomains: bool,
    preload: bool,
}

pub fn register_security_headers_builtins(env: &mut Environment) {
    env.define(
        "enable_security_headers".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "enable_security_headers",
            Some(0),
            |_args| {
                SECURITY_HEADERS_ENABLED.write(|enabled| *enabled = true);
                invalidate_security_headers_cache();
                Ok(Value::Bool(true))
            },
        )),
    );

    env.define(
        "disable_security_headers".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "disable_security_headers",
            Some(0),
            |_args| {
                SECURITY_HEADERS_ENABLED.write(|enabled| *enabled = false);
                invalidate_security_headers_cache();
                Ok(Value::Bool(true))
            },
        )),
    );

    env.define(
        "security_headers_enabled".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "security_headers_enabled",
            Some(0),
            |_args| {
                Ok(Value::Bool(
                    SECURITY_HEADERS_ENABLED.read(|enabled| *enabled),
                ))
            },
        )),
    );

    env.define(
        "set_csp".to_string(),
        Value::NativeFunction(NativeFunction::new("set_csp", None, |args| {
            if !(1..=2).contains(&args.len()) {
                return Err(format!(
                    "set_csp() takes a policy and an optional report_only, got {} arguments",
                    args.len()
                ));
            }
            let policy = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "set_csp() expects string policy, got {}",
                        other.type_name()
                    ))
                }
            };
            let report_only = args.get(1).map(|v| v.is_truthy()).unwrap_or(false);

            SECURITY_HEADERS_CONFIG.write(|config| {
                if report_only {
                    config.csp_report_only = Some(policy.to_string());
                } else {
                    config.csp = Some(policy.to_string());
                }
            });
            invalidate_security_headers_cache();
            Ok(Value::Null)
        })),
    );

    env.define(
        "set_csp_default_src".to_string(),
        Value::NativeFunction(NativeFunction::new("set_csp_default_src", None, |args| {
            let sources: Vec<String> = args
                .iter()
                .filter_map(|v| {
                    if let Value::String(s) = v {
                        Some(s.to_string())
                    } else {
                        None
                    }
                })
                .collect();
            let policy = format!("default-src {}", sources.join(" "));
            SECURITY_HEADERS_CONFIG.write(|config| {
                config.csp = Some(policy);
            });
            invalidate_security_headers_cache();
            Ok(Value::Null)
        })),
    );

    env.define(
        "set_csp_script_src".to_string(),
        Value::NativeFunction(NativeFunction::new("set_csp_script_src", Some(1), |args| {
            let sources: Vec<String> = args
                .iter()
                .filter_map(|v| {
                    if let Value::String(s) = v {
                        Some(s.to_string())
                    } else {
                        None
                    }
                })
                .collect();
            let policy = format!("script-src {}", sources.join(" "));
            SECURITY_HEADERS_CONFIG.write(|config| {
                config.csp = Some(policy);
            });
            invalidate_security_headers_cache();
            Ok(Value::Null)
        })),
    );

    env.define(
        "set_csp_style_src".to_string(),
        Value::NativeFunction(NativeFunction::new("set_csp_style_src", Some(1), |args| {
            let sources: Vec<String> = args
                .iter()
                .filter_map(|v| {
                    if let Value::String(s) = v {
                        Some(s.to_string())
                    } else {
                        None
                    }
                })
                .collect();
            let policy = format!("style-src {}", sources.join(" "));
            SECURITY_HEADERS_CONFIG.write(|config| {
                config.csp = Some(policy);
            });
            invalidate_security_headers_cache();
            Ok(Value::Null)
        })),
    );

    env.define(
        "set_hsts".to_string(),
        Value::NativeFunction(NativeFunction::new("set_hsts", None, |args| {
            if !(1..=3).contains(&args.len()) {
                return Err(format!(
                    "set_hsts() takes a max_age and optional include_subdomains and preload, got {} arguments",
                    args.len()
                ));
            }
            let max_age = match &args[0] {
                Value::Int(i) => *i as u64,
                other => {
                    return Err(format!(
                        "set_hsts() expects int max_age, got {}",
                        other.type_name()
                    ))
                }
            };
            let flag = |index: usize, name: &str, default: bool| match args.get(index) {
                None | Some(Value::Null) => Ok(default),
                Some(Value::Bool(b)) => Ok(*b),
                Some(other) => Err(format!(
                    "set_hsts() expects a boolean {name}, got {}",
                    other.type_name()
                )),
            };
            let include_subdomains = flag(1, "include_subdomains", true)?;
            let preload = flag(2, "preload", false)?;

            SECURITY_HEADERS_CONFIG.write(|config| {
                config.hsts = Some(HstsConfig {
                    max_age,
                    include_subdomains,
                    preload,
                });
            });
            invalidate_security_headers_cache();
            Ok(Value::Null)
        })),
    );

    env.define(
        "prevent_clickjacking".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "prevent_clickjacking",
            Some(0),
            |_args| {
                SECURITY_HEADERS_CONFIG.write(|config| {
                    config.x_frame_options = Some("DENY".to_string());
                });
                invalidate_security_headers_cache();
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "allow_same_origin_frames".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "allow_same_origin_frames",
            Some(0),
            |_args| {
                SECURITY_HEADERS_CONFIG.write(|config| {
                    config.x_frame_options = Some("SAMEORIGIN".to_string());
                });
                invalidate_security_headers_cache();
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "set_xss_protection".to_string(),
        Value::NativeFunction(NativeFunction::new("set_xss_protection", Some(1), |args| {
            let mode = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "set_xss_protection() expects string mode, got {}",
                        other.type_name()
                    ))
                }
            };
            SECURITY_HEADERS_CONFIG.write(|config| {
                config.xss_protection = Some(format!("1; mode={}", mode));
            });
            invalidate_security_headers_cache();
            Ok(Value::Null)
        })),
    );

    env.define(
        "set_content_type_options".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "set_content_type_options",
            Some(0),
            |_args| {
                SECURITY_HEADERS_CONFIG.write(|config| {
                    config.x_content_type_options = true;
                });
                invalidate_security_headers_cache();
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "set_referrer_policy".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "set_referrer_policy",
            Some(1),
            |args| {
                let policy = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "set_referrer_policy() expects string policy, got {}",
                            other.type_name()
                        ))
                    }
                };
                SECURITY_HEADERS_CONFIG.write(|config| {
                    config.referrer_policy = Some(policy.to_string());
                });
                invalidate_security_headers_cache();
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "set_permissions_policy".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "set_permissions_policy",
            Some(1),
            |args| {
                let policy = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "set_permissions_policy() expects string policy, got {}",
                            other.type_name()
                        ))
                    }
                };
                SECURITY_HEADERS_CONFIG.write(|config| {
                    config.permissions_policy = Some(policy.to_string());
                });
                invalidate_security_headers_cache();
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "set_coep".to_string(),
        Value::NativeFunction(NativeFunction::new("set_coep", Some(1), |args| {
            let policy = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "set_coep() expects string policy, got {}",
                        other.type_name()
                    ))
                }
            };
            SECURITY_HEADERS_CONFIG.write(|config| {
                config.cross_origin_embedder_policy = Some(policy.to_string());
            });
            invalidate_security_headers_cache();
            Ok(Value::Null)
        })),
    );

    env.define(
        "set_coop".to_string(),
        Value::NativeFunction(NativeFunction::new("set_coop", Some(1), |args| {
            let policy = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "set_coop() expects string policy, got {}",
                        other.type_name()
                    ))
                }
            };
            SECURITY_HEADERS_CONFIG.write(|config| {
                config.cross_origin_opener_policy = Some(policy.to_string());
            });
            invalidate_security_headers_cache();
            Ok(Value::Null)
        })),
    );

    env.define(
        "set_corp".to_string(),
        Value::NativeFunction(NativeFunction::new("set_corp", Some(1), |args| {
            let policy = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "set_corp() expects string policy, got {}",
                        other.type_name()
                    ))
                }
            };
            SECURITY_HEADERS_CONFIG.write(|config| {
                config.cross_origin_resource_policy = Some(policy.to_string());
            });
            invalidate_security_headers_cache();
            Ok(Value::Null)
        })),
    );

    env.define(
        "secure_headers".to_string(),
        Value::NativeFunction(NativeFunction::new("secure_headers", Some(0), |_args| {
            SECURITY_HEADERS_CONFIG.write(|config| {
                config.x_frame_options = Some("SAMEORIGIN".to_string());
                config.x_content_type_options = true;
                config.referrer_policy = Some("strict-origin-when-cross-origin".to_string());
                config.permissions_policy =
                    Some("geolocation=(), microphone=(), camera=()".to_string());
                // SEC-056: HSTS in the standard preset (was previously only
                // in `secure_headers_strict`). 1-year max-age + includeSubDomains
                // is the operator-friendly baseline RFC 6797 recommends; bump
                // to preload-eligible later by upgrading to `_strict`.
                config.hsts = Some(HstsConfig {
                    max_age: 31_536_000,
                    include_subdomains: true,
                    preload: false,
                });
            });
            invalidate_security_headers_cache();
            Ok(Value::Null)
        })),
    );

    env.define(
        "secure_headers_basic".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "secure_headers_basic",
            Some(0),
            |_args| {
                SECURITY_HEADERS_CONFIG.write(|config| {
                    config.x_frame_options = Some("SAMEORIGIN".to_string());
                    config.x_content_type_options = true;
                });
                invalidate_security_headers_cache();
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "secure_headers_strict".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "secure_headers_strict",
            Some(0),
            |_args| {
                SECURITY_HEADERS_CONFIG.write(|config| {
                    config.csp = Some(
                        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'"
                            .to_string(),
                    );
                    config.hsts = Some(HstsConfig {
                        max_age: 31536000,
                        include_subdomains: true,
                        preload: false,
                    });
                    config.x_frame_options = Some("DENY".to_string());
                    config.x_content_type_options = true;
                    config.referrer_policy = Some("strict-origin".to_string());
                    config.permissions_policy =
                        Some("geolocation=(), microphone=(), camera=()".to_string());
                    config.cross_origin_embedder_policy = Some("require-corp".to_string());
                });
                invalidate_security_headers_cache();
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "secure_headers_api".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "secure_headers_api",
            Some(0),
            |_args| {
                SECURITY_HEADERS_CONFIG.write(|config| {
                    config.x_content_type_options = true;
                    config.referrer_policy = Some("strict-origin".to_string());
                });
                invalidate_security_headers_cache();
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "reset_security_headers".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "reset_security_headers",
            Some(0),
            |_args| {
                SECURITY_HEADERS_CONFIG.write(|config| {
                    *config = SecurityHeadersConfig::default();
                });
                invalidate_security_headers_cache();
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "get_security_headers".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "get_security_headers",
            Some(0),
            |_args| {
                let config = SECURITY_HEADERS_CONFIG.read(|config| config.clone());
                let mut headers: HashPairs = HashPairs::default();

                if let Some(ref csp) = config.csp {
                    headers.insert(
                        HashKey::String("Content-Security-Policy".into()),
                        Value::String(csp.clone().into()),
                    );
                }
                if let Some(ref csp_ro) = config.csp_report_only {
                    headers.insert(
                        HashKey::String("Content-Security-Policy-Report-Only".into()),
                        Value::String(csp_ro.clone().into()),
                    );
                }
                if let Some(ref hsts) = config.hsts {
                    let mut hsts_val = format!("max-age={}", hsts.max_age);
                    if hsts.include_subdomains {
                        hsts_val.push_str("; includeSubDomains");
                    }
                    if hsts.preload {
                        hsts_val.push_str("; preload");
                    }
                    headers.insert(
                        HashKey::String("Strict-Transport-Security".into()),
                        Value::String(hsts_val.into()),
                    );
                }
                if let Some(ref xfo) = config.x_frame_options {
                    headers.insert(
                        HashKey::String("X-Frame-Options".into()),
                        Value::String(xfo.clone().into()),
                    );
                }
                if config.x_content_type_options {
                    headers.insert(
                        HashKey::String("X-Content-Type-Options".into()),
                        Value::String("nosniff".into()),
                    );
                }
                if let Some(ref xss) = config.xss_protection {
                    headers.insert(
                        HashKey::String("X-XSS-Protection".into()),
                        Value::String(xss.clone().into()),
                    );
                }
                if let Some(ref rp) = config.referrer_policy {
                    headers.insert(
                        HashKey::String("Referrer-Policy".into()),
                        Value::String(rp.clone().into()),
                    );
                }
                if let Some(ref pp) = config.permissions_policy {
                    headers.insert(
                        HashKey::String("Permissions-Policy".into()),
                        Value::String(pp.clone().into()),
                    );
                }
                if let Some(ref coep) = config.cross_origin_embedder_policy {
                    headers.insert(
                        HashKey::String("Cross-Origin-Embedder-Policy".into()),
                        Value::String(coep.clone().into()),
                    );
                }
                if let Some(ref coop) = config.cross_origin_opener_policy {
                    headers.insert(
                        HashKey::String("Cross-Origin-Opener-Policy".into()),
                        Value::String(coop.clone().into()),
                    );
                }
                if let Some(ref corp) = config.cross_origin_resource_policy {
                    headers.insert(
                        HashKey::String("Cross-Origin-Resource-Policy".into()),
                        Value::String(corp.clone().into()),
                    );
                }

                Ok(Value::Hash(std::rc::Rc::new(std::cell::RefCell::new(
                    headers,
                ))))
            },
        )),
    );
}

pub fn get_security_headers() -> Vec<(String, String)> {
    let mut headers = Vec::new();
    append_security_headers(&mut headers);
    headers
}

/// Append this thread's cached security headers to `out` — the response path's
/// form of [`get_security_headers`], which skips the intermediate `Vec` (and,
/// with headers disabled, does no work beyond the version check).
pub fn append_security_headers(out: &mut Vec<(String, String)>) {
    let current_version = SECURITY_HEADERS_VERSION.load(Ordering::Acquire);

    CACHED_SECURITY_HEADERS.with(|cache| {
        {
            let cached = cache.borrow();
            if cached.0 == current_version {
                out.extend(cached.1.iter().cloned());
                return;
            }
        }

        // Rebuild from global state (only once per thread per config change)
        let headers = build_security_headers_vec();
        out.extend(headers.iter().cloned());
        *cache.borrow_mut() = (current_version, headers);
    })
}

/// Build the security headers Vec from global RwLock state.
fn build_security_headers_vec() -> Vec<(String, String)> {
    if !SECURITY_HEADERS_ENABLED.read(|enabled| *enabled) {
        return Vec::new();
    }

    let config = SECURITY_HEADERS_CONFIG.read(|config| config.clone());

    let mut headers: Vec<(String, String)> = Vec::new();

    if let Some(csp) = config.csp {
        headers.push(("Content-Security-Policy".to_string(), csp));
    }
    if let Some(csp_ro) = config.csp_report_only {
        headers.push(("Content-Security-Policy-Report-Only".to_string(), csp_ro));
    }
    if let Some(hsts) = config.hsts {
        let mut hsts_val = format!("max-age={}", hsts.max_age);
        if hsts.include_subdomains {
            hsts_val.push_str("; includeSubDomains");
        }
        if hsts.preload {
            hsts_val.push_str("; preload");
        }
        headers.push(("Strict-Transport-Security".to_string(), hsts_val));
    }
    // SEC-056: baseline X-Frame-Options + X-Content-Type-Options always
    // fire when headers are enabled, even if the app didn't pick a
    // preset. SAMEORIGIN is the operator-friendly default (DENY would
    // break legitimate same-origin embeds like dashboard widgets) and
    // `nosniff` blocks MIME-confusion attacks at near-zero cost. The
    // `x_content_type_options` flag is kept on the struct so future
    // overrides can opt out, but the current emission is unconditional
    // because `nosniff` is the only value the header takes anyway.
    headers.push((
        "X-Frame-Options".to_string(),
        config
            .x_frame_options
            .unwrap_or_else(|| "SAMEORIGIN".to_string()),
    ));
    headers.push(("X-Content-Type-Options".to_string(), "nosniff".to_string()));
    if let Some(xss) = config.xss_protection {
        headers.push(("X-XSS-Protection".to_string(), xss));
    }
    // Baseline `Referrer-Policy`, on the same footing as the two above.
    //
    // Without it, browsers send the full URL of the current page as the
    // `Referer` on every outbound link and asset — so a page whose path or
    // query carries a token, an id or a search term hands that to every third
    // party it links to or loads a script from. `strict-origin-when-cross-origin`
    // is the modern browser default and costs nothing: same-origin navigation
    // keeps the full URL (so analytics and server logs are unchanged), and
    // cross-origin requests see only the origin.
    headers.push((
        "Referrer-Policy".to_string(),
        config
            .referrer_policy
            .unwrap_or_else(|| "strict-origin-when-cross-origin".to_string()),
    ));
    if let Some(pp) = config.permissions_policy {
        headers.push(("Permissions-Policy".to_string(), pp));
    }
    if let Some(coep) = config.cross_origin_embedder_policy {
        headers.push(("Cross-Origin-Embedder-Policy".to_string(), coep));
    }
    if let Some(coop) = config.cross_origin_opener_policy {
        headers.push(("Cross-Origin-Opener-Policy".to_string(), coop));
    }
    if let Some(corp) = config.cross_origin_resource_policy {
        headers.push(("Cross-Origin-Resource-Policy".to_string(), corp));
    }

    headers
}

/// SEC-056: flip the global on/off switch from Rust. Used by the
/// server boot to turn headers off in `--dev` mode (so the dev bar's
/// inline scripts and the dev REPL aren't second-guessed by a CSP that
/// the operator didn't actually configure).
pub fn set_security_headers_enabled(enabled: bool) {
    {
        SECURITY_HEADERS_ENABLED.write(|guard| *guard = enabled);
        invalidate_security_headers_cache();
    }
}

pub fn security_headers_enabled() -> bool {
    // Use the cached headers to check — if cache is valid and empty, headers are disabled
    let current_version = SECURITY_HEADERS_VERSION.load(Ordering::Acquire);
    CACHED_SECURITY_HEADERS.with(|cache| {
        let cached = cache.borrow();
        if cached.0 == current_version {
            return !cached.1.is_empty();
        }
        drop(cached);
        // Fall back to the shared value
        SECURITY_HEADERS_ENABLED.read(|enabled| *enabled)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serialize tests that mutate the global config / enable flag so
    /// they don't trample each other under `cargo test`'s default
    /// thread pool.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn reset() {
        SECURITY_HEADERS_CONFIG.write(|cfg| *cfg = SecurityHeadersConfig::default());
        SECURITY_HEADERS_ENABLED.write(|enabled| *enabled = true);
        invalidate_security_headers_cache();
    }

    /// Regression: the thread-local cache must not start out looking valid.
    /// It seeded `(0, vec![])` while the global version counter also starts at
    /// 0, so a fresh worker thread compared equal, returned the empty vector,
    /// and every default-configured production response shipped without the
    /// SEC-056 baseline headers. Goes through `get_security_headers()` (the
    /// function `serve` actually calls) on a thread that has never touched the
    /// cache — the other tests call `build_security_headers_vec()` directly and
    /// so never exercised this path.
    #[test]
    fn get_security_headers_emits_baseline_on_a_fresh_thread() {
        let _g = TEST_LOCK.lock().unwrap();
        reset();

        let headers = std::thread::spawn(get_security_headers).join().unwrap();

        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "X-Frame-Options" && v == "SAMEORIGIN"),
            "fresh thread got no X-Frame-Options: {headers:?}"
        );
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "X-Content-Type-Options" && v == "nosniff"),
            "fresh thread got no nosniff: {headers:?}"
        );
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "Referrer-Policy" && v == "strict-origin-when-cross-origin"),
            "fresh thread got no Referrer-Policy: {headers:?}"
        );
        // And the same thread must keep returning them once cached.
        assert!(!get_security_headers().is_empty());
    }

    #[test]
    fn default_state_is_enabled_with_baseline_headers() {
        // SEC-056: an unconfigured app must still emit
        // X-Frame-Options: SAMEORIGIN and X-Content-Type-Options:
        // nosniff. Pre-SEC-056, both required an explicit preset call.
        let _g = TEST_LOCK.lock().unwrap();
        reset();

        let headers = build_security_headers_vec();
        let xfo = headers.iter().find(|(k, _)| k == "X-Frame-Options");
        assert_eq!(xfo, Some(&("X-Frame-Options".into(), "SAMEORIGIN".into())));
        let xcto = headers.iter().find(|(k, _)| k == "X-Content-Type-Options");
        assert_eq!(
            xcto,
            Some(&("X-Content-Type-Options".into(), "nosniff".into()))
        );
    }

    #[test]
    fn secure_headers_preset_includes_hsts() {
        // SEC-056: HSTS used to live only in `secure_headers_strict`.
        // The standard `secure_headers()` preset now sets a 1-year
        // max-age + includeSubDomains baseline.
        let _g = TEST_LOCK.lock().unwrap();
        reset();

        // Mimic the `secure_headers()` builtin body.
        {
            SECURITY_HEADERS_CONFIG.write(|config| {
                config.x_frame_options = Some("SAMEORIGIN".to_string());
                config.x_content_type_options = true;
                config.referrer_policy = Some("strict-origin-when-cross-origin".to_string());
                config.permissions_policy =
                    Some("geolocation=(), microphone=(), camera=()".to_string());
                config.hsts = Some(HstsConfig {
                    max_age: 31_536_000,
                    include_subdomains: true,
                    preload: false,
                });
            });
            invalidate_security_headers_cache();
        }

        let headers = build_security_headers_vec();
        let hsts = headers
            .iter()
            .find(|(k, _)| k == "Strict-Transport-Security")
            .expect("standard preset must emit HSTS (SEC-056)");
        assert!(
            hsts.1.contains("max-age=31536000") && hsts.1.contains("includeSubDomains"),
            "unexpected HSTS shape: {}",
            hsts.1
        );
    }

    #[test]
    fn set_security_headers_enabled_false_emits_no_headers() {
        // SEC-056: dev mode (and an explicit operator opt-out) must be
        // able to silence the baseline.
        let _g = TEST_LOCK.lock().unwrap();
        reset();

        set_security_headers_enabled(false);
        assert!(
            build_security_headers_vec().is_empty(),
            "disabled state must emit zero headers"
        );

        // Restore for the next test.
        set_security_headers_enabled(true);
    }
}
