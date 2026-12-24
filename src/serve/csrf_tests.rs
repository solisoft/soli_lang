//! Each condition of the CSRF barriers, turned one at a time: written from the
//! mutants nothing saw (#1161).
use super::super::tests::{make_headers, make_request_data, ENV_TEST_LOCK};
use super::declared_host_tests::HOSTS_LOCK;
use super::*;
use crate::interpreter::builtins::session::{ensure_csrf_token, set_current_session_id};
use crate::interpreter::builtins::trust_proxy::TRUST_PROXY_ENABLED;
use crate::serve::{cors, tenant};

const FORM: &str = "application/x-www-form-urlencoded";
const MULTIPART: &str = "multipart/form-data; boundary=x";

/// Run in an application of its own (its skip patterns, its CORS rules, its
/// trust in a proxy), with the CSRF variables set to `env` and nothing else.
fn alone<R>(env: &[(&str, &str)], body: impl FnOnce() -> R) -> R {
    let _hosts = HOSTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _env = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let names = ["SOLI_APP_HOSTS", "SOLI_DISABLE_CSRF", "SOLI_CSRF_TOKENS"];
    let previous = names.map(|name| std::env::var(name).ok());
    for name in names {
        match env.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
    set_current_session_id(None);
    let out = tenant::scoped(tenant::register(std::env::temp_dir()), body);
    set_current_session_id(None);
    for (name, value) in names.iter().zip(previous) {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
    out
}

fn said(result: Result<(), String>) -> String {
    result.err().unwrap_or_default()
}

fn posted(headers: &[(&str, &str)], path: &str) -> String {
    said(check_csrf_origin(
        &make_headers(headers),
        "POST",
        path,
        false,
    ))
}

#[test]
fn a_skip_pattern_is_kept_once() {
    alone(&[], || {
        for pattern in ["/a/*", "/b", "/a/*", "/b"] {
            register_csrf_skip_pattern(pattern.to_string());
        }
        assert_eq!(CSRF_SKIP_PATTERNS.read(|kept| kept.clone()), ["/a/*", "/b"]);
        assert!(csrf_skipped_by_app("/a/1") && csrf_skipped_by_app("/b"));
        assert!(!csrf_skipped_by_app("/c") && !csrf_skipped_by_app("/b/1"));
    });
}

#[test]
fn every_reserved_path_is_reserved_and_no_neighbour() {
    for path in [
        "/__coverage__",
        "/__livereload",
        "/__livereload_ws",
        "/__soli/x",
        "/__solidev/x",
        "/__dev/x",
        "/__livereload/x",
    ] {
        assert!(is_reserved_framework_path(path), "{path}");
        assert!(is_framework_path(path), "{path}");
        assert!(!is_operator_dashboard_path(path), "{path}");
    }
    for page in ["jobs", "errors", "slow_queries", "spam", "mobile", "push"] {
        for path in [format!("/__soli/{page}"), format!("/__soli/{page}/1")] {
            assert!(is_operator_dashboard_path(&path), "{path}");
            assert!(is_reserved_framework_path(&path), "{path}");
            assert!(!is_framework_path(&path), "{path}");
        }
        assert!(!is_operator_dashboard_path(&format!("/__soli/{page}x")));
        assert!(!is_operator_dashboard_path(&format!("/{page}")));
    }
}

#[test]
fn an_undeclared_host_is_local_or_refused() {
    alone(&[], || {
        for local in [
            "localhost",
            "LOCALHOST:80",
            "a.localhost",
            "a.test:3000",
            "127.0.0.1",
            "10.1.2.3:80",
            "169.254.1.1",
            "[::1]",
            "[fc00::1]:80",
            "[fd12:3456::1]",
        ] {
            assert!(is_declared_host(local), "{local}");
        }
        for remote in [
            "",
            "example.com",
            "localhost.example.com",
            "nottest",
            "localhost:80x",
            "8.8.8.8:80",
            "[2001:db8::1]:80",
            "[fe80::1]",
        ] {
            assert!(!is_declared_host(remote), "{remote}");
        }
        assert_eq!(primary_declared_host(), None);
    });
    alone(
        &[("SOLI_APP_HOSTS", " ,, app.example.com , b.example.com")],
        || {
            assert_eq!(primary_declared_host().as_deref(), Some("app.example.com"));
            assert!(is_declared_host("B.example.com:8443"));
            assert!(!is_declared_host("localhost") && !is_declared_host(""));
        },
    );
    // Declared with its port, it is that port.
    alone(&[("SOLI_APP_HOSTS", "app.example.com:8443")], || {
        assert!(is_declared_host("app.example.com:8443"));
        assert!(!is_declared_host("app.example.com:9000"));
        assert!(!is_declared_host("app.example.com"));
    });
}

#[test]
fn the_kill_switch_and_strict_mode_are_what_they_say() {
    for (value, off) in [
        ("1", true),
        (" TRUE ", true),
        ("yes", true),
        ("0", false),
        ("", false),
        ("false", false),
    ] {
        alone(&[("SOLI_DISABLE_CSRF", value)], || {
            assert_eq!(csrf_disabled_by_env(), off, "{value:?}");
            let cross = [("host", "a.com"), ("origin", "https://evil.test")];
            assert_eq!(posted(&cross, "/x").is_empty(), off);
            let forged = make_request_data(&[("x-csrf-token", "forged")], "", None);
            assert_eq!(verify_csrf_token(&forged, "POST", "/x").is_ok(), off);
        });
    }
    for (value, strict) in [(" Require ", true), ("", false), ("required", false)] {
        alone(&[("SOLI_CSRF_TOKENS", value)], || {
            assert_eq!(csrf_tokens_required(), strict, "{value:?}");
        });
    }
    alone(&[], || {
        assert!(!csrf_disabled_by_env() && !csrf_tokens_required());
    });
}

#[test]
fn only_a_posted_form_names_another_verb() {
    let of = |method: &'static str, body: &str, kind: Option<&str>, form: &[(&str, &str)]| {
        let form: Vec<(String, String)> = form
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let form = (!form.is_empty()).then_some(form);
        apply_form_method_override(Cow::Borrowed(method), body, kind, form.as_deref()).into_owned()
    };
    for (named, verb) in [
        ("put", "PUT"),
        ("PATCH", "PATCH"),
        (" Delete ", "DELETE"),
        ("GET", "POST"),
        ("", "POST"),
    ] {
        let body = format!("a=1&_method={named}");
        assert_eq!(of("POST", &body, Some(FORM), &[]), verb, "{named}");
        let form = [("a", "put"), ("_method", named), ("b", "put")];
        assert_eq!(of("POST", "", Some(MULTIPART), &form), verb, "{named}");
        for kind in [None, Some("application/json"), Some("text/plain")] {
            assert_eq!(of("POST", &body, kind, &form), "POST", "{kind:?}");
        }
        // Each body is read by its own content type.
        assert_eq!(of("POST", &body, Some(MULTIPART), &[]), "POST");
        assert_eq!(of("POST", "", Some(FORM), &form), "POST");
        for method in ["GET", "PUT"] {
            assert_eq!(of(method, &body, Some(FORM), &form), method);
        }
    }
}

#[test]
fn a_token_is_read_where_the_request_carries_it() {
    alone(&[], || {
        let token = ensure_csrf_token().unwrap_or_default();
        assert!(!token.is_empty());
        let check = |headers: &[(&str, &str)], body: &str, form: &[(&str, &str)]| {
            let form: Vec<(String, String)> = form
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let data = make_request_data(headers, body, Some(form));
            said(verify_csrf_token(&data, "POST", "/posts"))
        };
        let (good, bad) = (format!("_csrf_token={token}"), "_csrf_token=forged");
        let mismatch = "CSRF token does not match the session's";
        assert_eq!(check(&[("content-type", FORM)], &good, &[]), "");
        assert_eq!(check(&[("content-type", FORM)], bad, &[]), mismatch);
        // The field, not its neighbours.
        let field = [("a", "forged"), ("_csrf_token", &token), ("b", "forged")];
        assert_eq!(check(&[("content-type", MULTIPART)], "", &field), "");
        let field = [("a", &token[..]), ("_csrf_token", "forged")];
        assert_eq!(check(&[("content-type", MULTIPART)], "", &field), mismatch);
        // The header comes first, unless it is blank.
        for (header, says) in [(&token[..], ""), ("forged", mismatch)] {
            for body in [&good[..], bad] {
                let headers = [("content-type", FORM), ("x-csrf-token", header)];
                assert_eq!(check(&headers, body, &[]), says);
            }
        }
        let blank = [("content-type", FORM), ("x-csrf-token", " ")];
        assert_eq!(check(&blank, &good, &[]), "");
        assert_eq!(check(&blank, bad, &[]), mismatch);
        // A body that is not a form carries none.
        assert_eq!(check(&[("content-type", "text/plain")], bad, &field), "");
        assert_eq!(check(&[], bad, &field), "");
        // Nor is one checked on a safe method or an exempt path.
        let forged = make_request_data(&[("x-csrf-token", "forged")], "", None);
        for (method, path, refused) in [
            ("GET", "/posts", false),
            ("HEAD", "/posts", false),
            ("OPTIONS", "/posts", false),
            ("PUT", "/posts", true),
            ("DELETE", "/posts", true),
            ("POST", "/__dev/repl", false),
            ("POST", "/__soli/jobs/1/retry", true),
        ] {
            let result = verify_csrf_token(&forged, method, path);
            assert_eq!(result.is_err(), refused, "{method} {path}");
        }
        register_csrf_skip_pattern("/hooks/*".to_string());
        assert!(verify_csrf_token(&forged, "POST", "/hooks/1").is_ok());
        assert!(verify_csrf_token(&forged, "POST", "/hooking").is_err());
    });
    alone(&[], || {
        let forged = make_request_data(&[("x-csrf-token", "forged")], "", None);
        let refusal = said(verify_csrf_token(&forged, "POST", "/posts"));
        assert!(refusal.contains("holds none"), "{refusal}");
    });
}

#[test]
fn strict_mode_wants_a_token_on_a_form_that_is_the_apps() {
    let refused = |kind: &str, path: &str| {
        let data = make_request_data(&[("content-type", kind)], "a=1", None);
        verify_csrf_token(&data, "POST", path).is_err()
    };
    alone(&[("SOLI_CSRF_TOKENS", "require")], || {
        for kind in [FORM, MULTIPART] {
            assert!(refused(kind, "/posts"), "{kind}");
            // The framework renders these forms, which hold no session token.
            assert!(!refused(kind, "/__soli/jobs/1/retry"), "{kind}");
        }
        assert!(!refused("application/json", "/posts"));
        assert!(!refused("application/json", "/__soli/jobs/1/retry"));
    });
    alone(&[], || {
        assert!(!refused(FORM, "/posts"));
        assert!(!refused("application/json", "/posts"));
    });
}

#[test]
fn an_origin_or_a_referer_is_the_site_or_a_declared_host() {
    alone(&[("SOLI_APP_HOSTS", "app.example.com")], || {
        for header in ["origin", "referer"] {
            for (value, accepted) in [
                ("https://local.test", true),
                ("https://app.example.com", true),
                ("https://evil.test", false),
                ("evil", false),
            ] {
                let says = posted(&[("host", "local.test"), (header, value)], "/x");
                assert_eq!(says.is_empty(), accepted, "{header} {value}: {says}");
            }
        }
        assert!(posted(&[("origin", "https://a.com")], "/x").contains("missing Host"));
        assert!(posted(&[("host", "a.com"), ("origin", "NULL")], "/x").contains("null"));
        // The origin decides before the referer.
        let both = [
            ("host", "local.test"),
            ("origin", "https://evil.test"),
            ("referer", "https://local.test/"),
        ];
        assert!(posted(&both, "/x").contains("Origin"));
    });
}

#[test]
fn plain_http_is_not_the_https_site() {
    let post = |origin: &str, proto: &str| {
        let headers = [
            ("host", "app.example.com"),
            ("origin", origin),
            ("x-forwarded-proto", proto),
        ];
        posted(&headers, "/x")
    };
    let (http, https) = ("http://app.example.com", "https://app.example.com");
    alone(&[], || {
        // Nobody to believe: the header is the client's own.
        assert_eq!(post(http, "https"), "");
        TRUST_PROXY_ENABLED.write(|on| *on = true);
        assert!(post(http, "https").contains("plain http"));
        assert!(post(http, " HTTPS , http").contains("plain http"));
        assert_eq!(post(http, "http"), "");
        assert_eq!(post(https, "https"), "");
    });
}

#[test]
fn a_cors_rule_opens_its_path_to_its_origin() {
    alone(&[], || {
        cors::register_cors_rule(cors::CorsRule {
            pattern: "/api/*".to_string(),
            origins: vec!["https://partner.test".to_string()],
            methods: vec!["POST".to_string()],
            allow_headers: Vec::new(),
            expose_headers: Vec::new(),
            credentials: false,
            max_age: 0,
        });
        let from = |origin, path| posted(&[("host", "a.com"), ("origin", origin)], path);
        assert_eq!(from("https://partner.test", "/api/x"), "");
        assert_ne!(from("https://evil.test", "/api/x"), "");
        assert_ne!(from("https://partner.test", "/x"), "");
    });
}
