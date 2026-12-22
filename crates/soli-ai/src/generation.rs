//! LLM text completion via an OpenAI-compatible `chat/completions` endpoint.
//!
//! The completion API is feature-gated behind `llm` (enabled by default).
//! Configure via environment:
//!   SOLI_LLM_URL=https://api.openai.com/v1/chat/completions (default)
//!   SOLI_LLM_API_KEY=sk-...        (optional — local vLLM / Ollama / llama.cpp
//!                                   servers often don't require one)
//!   SOLI_LLM_MODEL=gpt-4o-mini     (default)
//!   SOLI_LLM_TEMPERATURE=0.7       (optional)
//!   SOLI_LLM_MAX_TOKENS=1024       (optional)
//!   SOLI_LLM_TIMEOUT_SECS=600      (default; bounds a hung endpoint)
//!
//! Centralising the endpoint + key here (rather than in application Soli code)
//! keeps credentials out of the app and gives one place to reason about where
//! prompts are sent — a single point for GDPR / data-residency review.

/// How long to wait for the endpoint: for the whole answer of a completion,
/// for the next bytes of a streamed one. ureq has no limit of its own, so an
/// endpoint that took the request and never answered held its worker for good.
/// Ten minutes leaves a slow local model its time; override with
/// `SOLI_LLM_TIMEOUT_SECS`, where `0` or unset is the default.
#[cfg(feature = "llm")]
fn llm_timeout() -> std::time::Duration {
    let secs = crate::platform::env::var("SOLI_LLM_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(600);
    std::time::Duration::from_secs(secs)
}

/// Generate a chat completion from a `system` + `user` prompt by POSTing to an
/// external OpenAI-compatible endpoint. Returns `None` if the endpoint is
/// unreachable, the request fails, or the response has no completion text.
#[cfg(feature = "llm")]
pub fn generate_completion(system: &str, user: &str) -> Option<String> {
    let url = crate::platform::env::var("SOLI_LLM_URL")
        .unwrap_or_else(|_| "https://api.openai.com/v1/chat/completions".to_string());
    let model =
        crate::platform::env::var("SOLI_LLM_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_string());

    let mut body = serde_json::json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
    });

    // Optional generation controls — only sent when explicitly configured so
    // servers keep their own defaults otherwise.
    if let Some(temperature) = crate::platform::env::var("SOLI_LLM_TEMPERATURE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
    {
        body["temperature"] = serde_json::json!(temperature);
    }
    if let Some(max_tokens) = crate::platform::env::var("SOLI_LLM_MAX_TOKENS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        body["max_tokens"] = serde_json::json!(max_tokens);
    }

    let api_key = crate::platform::env::var("SOLI_LLM_API_KEY")
        .ok()
        .filter(|k| !k.is_empty());

    let timeout = llm_timeout();
    let json: serde_json::Value = crate::platform::coop::run_blocking(move || {
        let mut request = ureq::post(&url)
            .timeout(timeout)
            .set("Content-Type", "application/json");
        // The API key is optional: many self-hosted OpenAI-compatible servers
        // accept unauthenticated requests. Only attach the header when set.
        if let Some(api_key) = api_key {
            request = request.set("Authorization", &format!("Bearer {}", api_key));
        }
        let response = request.send_json(&body).ok()?;
        response.into_json().ok()
    })?;
    let content = json["choices"][0]["message"]["content"].as_str()?;
    Some(content.to_string())
}

#[cfg(not(feature = "llm"))]
pub fn generate_completion(_system: &str, _user: &str) -> Option<String> {
    None
}

/// Stream a chat completion token-by-token from an OpenAI-compatible endpoint
/// (`stream: true`). `on_token` is invoked with each content delta as it
/// arrives and returns `false` to stop early (e.g. the client disconnected);
/// the accumulated full text is returned, or `None` if the request fails.
/// Blocking — call it from a worker thread (an `sse`/`stream` block).
#[cfg(feature = "llm")]
pub fn generate_completion_stream<F: FnMut(&str) -> bool>(
    system: &str,
    user: &str,
    mut on_token: F,
) -> Option<String> {
    use std::io::{BufRead, BufReader};

    let url = crate::platform::env::var("SOLI_LLM_URL")
        .unwrap_or_else(|_| "https://api.openai.com/v1/chat/completions".to_string());
    let model =
        crate::platform::env::var("SOLI_LLM_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_string());

    let mut body = serde_json::json!({
        "model": model,
        "stream": true,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
    });
    if let Some(temperature) = crate::platform::env::var("SOLI_LLM_TEMPERATURE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
    {
        body["temperature"] = serde_json::json!(temperature);
    }
    if let Some(max_tokens) = crate::platform::env::var("SOLI_LLM_MAX_TOKENS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        body["max_tokens"] = serde_json::json!(max_tokens);
    }

    // Between two reads, not over the whole answer: a long one that keeps
    // coming is a healthy one.
    let agent = ureq::AgentBuilder::new()
        .timeout_read(llm_timeout())
        .timeout_write(llm_timeout())
        .build();
    let mut request = agent.post(&url).set("Content-Type", "application/json");
    if let Ok(api_key) = crate::platform::env::var("SOLI_LLM_API_KEY") {
        if !api_key.is_empty() {
            request = request.set("Authorization", &format!("Bearer {}", api_key));
        }
    }

    let response = request.send_json(&body).ok()?;
    let reader = BufReader::new(response.into_reader());
    let mut full = String::new();
    // OpenAI streams `data: {json}\n\n` frames, ending with `data: [DONE]`.
    for line in reader.lines() {
        let line = match line {
            Ok(line) => line,
            // Gone quiet or cut off before a word of answer: a failed request.
            Err(_) if full.is_empty() => return None,
            // ignored: cut off part way, and what came was given out already
            Err(_) => break,
        };
        match parse_sse_delta(&line) {
            SseDelta::Token(tok) => {
                full.push_str(&tok);
                if !on_token(&tok) {
                    break; // consumer asked to stop (client gone)
                }
            }
            SseDelta::Done => break,
            SseDelta::Skip => {}
        }
    }
    Some(full)
}

/// The meaning of one line of an OpenAI streaming (`data:`) response.
#[cfg_attr(not(feature = "llm"), allow(dead_code))]
enum SseDelta {
    Token(String),
    Done,
    Skip,
}

/// Parse a single SSE line from a chat-completions stream into a content token,
/// the terminal `[DONE]` marker, or something to skip (keepalives, blank lines,
/// deltas without content). Pure — unit-testable without a network call.
#[cfg_attr(not(feature = "llm"), allow(dead_code))]
fn parse_sse_delta(line: &str) -> SseDelta {
    let Some(data) = line.trim().strip_prefix("data:") else {
        return SseDelta::Skip;
    };
    let data = data.trim();
    if data == "[DONE]" {
        return SseDelta::Done;
    }
    match serde_json::from_str::<serde_json::Value>(data) {
        Ok(json) => match json["choices"][0]["delta"]["content"].as_str() {
            Some(tok) if !tok.is_empty() => SseDelta::Token(tok.to_string()),
            _ => SseDelta::Skip,
        },
        Err(_) => SseDelta::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An endpoint that takes the request, sends `answer` and goes quiet.
    #[cfg(feature = "llm")]
    fn quiet_endpoint(answer: &'static [u8]) -> std::io::Result<String> {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/v1/chat/completions", listener.local_addr()?);
        std::thread::spawn(move || {
            let mut open = Vec::new();
            for mut socket in listener.incoming().flatten() {
                let mut request = [0u8; 4096];
                if socket.read(&mut request).is_ok() && socket.write_all(answer).is_ok() {
                    open.push(socket);
                }
            }
        });
        Ok(url)
    }

    /// One test for the three: they share the process environment.
    #[cfg(feature = "llm")]
    #[test]
    fn an_endpoint_that_goes_quiet_does_not_hold_the_caller() -> std::io::Result<()> {
        std::env::set_var("SOLI_LLM_TIMEOUT_SECS", "1");
        let started = std::time::Instant::now();

        std::env::set_var("SOLI_LLM_URL", quiet_endpoint(b"")?);
        assert_eq!(generate_completion("s", "u"), None);
        assert_eq!(generate_completion_stream("s", "u", |_| true), None);

        // Quiet after a first word: what came is kept, as when it hangs up.
        std::env::set_var(
            "SOLI_LLM_URL",
            quiet_endpoint(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                  data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            )?,
        );
        let mut tokens = Vec::new();
        let full = generate_completion_stream("s", "u", |token| {
            tokens.push(token.to_string());
            true
        });
        assert_eq!(full.as_deref(), Some("Hel"));
        assert_eq!(tokens, ["Hel"]);

        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        std::env::remove_var("SOLI_LLM_URL");
        std::env::remove_var("SOLI_LLM_TIMEOUT_SECS");
        assert_eq!(llm_timeout(), std::time::Duration::from_secs(600));
        Ok(())
    }

    #[test]
    fn parse_sse_delta_extracts_tokens_and_terminators() {
        assert!(matches!(
            parse_sse_delta(r#"data: {"choices":[{"delta":{"content":"Hel"}}]}"#),
            SseDelta::Token(t) if t == "Hel"
        ));
        assert!(matches!(parse_sse_delta("data: [DONE]"), SseDelta::Done));
        // role-only first delta, blank lines, and non-data lines are skipped
        assert!(matches!(
            parse_sse_delta(r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#),
            SseDelta::Skip
        ));
        assert!(matches!(parse_sse_delta(""), SseDelta::Skip));
        assert!(matches!(parse_sse_delta(": keepalive"), SseDelta::Skip));
        assert!(matches!(parse_sse_delta("data: not-json"), SseDelta::Skip));
    }
}

#[cfg(not(feature = "llm"))]
pub fn generate_completion_stream<F: FnMut(&str) -> bool>(
    _system: &str,
    _user: &str,
    _on_token: F,
) -> Option<String> {
    None
}
