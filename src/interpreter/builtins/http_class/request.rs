//! One HTTP.request implementation for controller calls and CLI futures.
use super::telemetry::{status_outcome, MeasuredSend, Timer};
use super::{
    apply_timeout, describe_request_error, read_response_body, send_logged_raw, user_http_client,
    HashKey, OutgoingBody, ResponseBody, ResponseMode, Value,
};
use reqwest::{header::HeaderMap, StatusCode};
#[cfg(not(target_arch = "wasm32"))]
use soli_stdlib::resilience::CircuitPermit;
use std::time::Duration;

type Reply = (StatusCode, HeaderMap, ResponseBody);

pub(super) struct FullRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<OutgoingBody>,
    pub timeout: Option<Duration>,
    pub follow: bool,
    pub mode: ResponseMode,
    pub policy: Option<Policy>,
}

pub(super) struct Policy {
    attempts: u32,
    base_delay: Duration,
    deadline: Duration,
    circuit: Option<String>,
}

impl Policy {
    pub(super) fn parse(
        options: Option<&Value>,
        method: &str,
        body: bool,
    ) -> Result<Option<Self>, String> {
        let Some(Value::Hash(options)) = options else {
            return Ok(None);
        };
        let options = options.borrow();
        let Some(value) = options.get(&HashKey::String("resilience".into())) else {
            return Ok(None);
        };
        let Value::Hash(settings) = value else {
            return Err("HTTP.request() resilience expects a hash".into());
        };
        if cfg!(target_arch = "wasm32") {
            return Err("HTTP.request() resilience requires the native runtime".into());
        }
        let mut policy = Self {
            attempts: 1,
            base_delay: Duration::from_millis(100),
            deadline: Duration::from_secs(30),
            circuit: None,
        };
        for (key, value) in settings.borrow().iter() {
            let (HashKey::String(key) | HashKey::Symbol(key)) = key else {
                return Err("HTTP.request() resilience expects option names".into());
            };
            match key.as_str() {
                "attempts" => match value {
                    Value::Int(n) if (1..=5).contains(n) => policy.attempts = *n as u32,
                    _ => {
                        return Err(
                            "HTTP.request() resilience attempts must be an Int from 1 to 5".into(),
                        )
                    }
                },
                "circuit" => match value {
                    Value::String(name) if !name.trim().is_empty() => {
                        policy.circuit = Some(name.to_string())
                    }
                    _ => {
                        return Err(
                            "HTTP.request() resilience circuit must be a non-empty String".into(),
                        )
                    }
                },
                "base_delay" | "deadline" => {
                    let seconds = match value {
                        Value::Int(n) => *n as f64,
                        Value::Float(n) => *n,
                        _ => f64::NAN,
                    };
                    let duration = Duration::try_from_secs_f64(seconds)
                        .ok()
                        .filter(|d| {
                            *d <= Duration::from_secs(86400)
                                && (!d.is_zero() || key.as_str() == "base_delay")
                        })
                        .ok_or_else(|| {
                            format!("HTTP.request() invalid resilience {key} in seconds")
                        })?;
                    if key.as_str() == "deadline" {
                        policy.deadline = duration;
                    } else {
                        policy.base_delay = duration;
                    }
                }
                _ => {
                    return Err(format!(
                        "HTTP.request() unknown resilience option \"{key}\""
                    ))
                }
            }
        }
        if policy.attempts > 1 && (body || !matches!(method, "GET" | "HEAD")) {
            return Err("HTTP.request() retries require GET or HEAD without a body".into());
        }
        Ok(Some(policy))
    }
}

fn reply_outcome(result: &Result<Reply, String>) -> &'static str {
    match result {
        Ok((status, _, _)) => status_outcome(*status),
        // ignored: a metric label; the caller gets the error
        Err(_) => "error",
    }
}

impl FullRequest {
    pub(super) async fn execute(mut self, logged: bool) -> Result<Reply, String> {
        if !matches!(
            self.method.as_str(),
            "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE"
        ) {
            return Err(format!("Unsupported HTTP method: {}", self.method));
        }
        let mut builder = user_http_client(self.follow).request(
            reqwest::Method::from_bytes(self.method.as_bytes()).map_err(|e| e.to_string())?,
            &self.url,
        );
        for (key, value) in &self.headers {
            builder = builder.header(key, value);
        }
        if let Some(body) = self.body.take() {
            builder = body.attach(builder)?;
        }
        let builder = apply_timeout(builder, self.timeout);
        let mut timer = Timer::start(
            crate::metrics::ClientPhase::Request,
            &self.method,
            &self.url,
        );
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(policy) = self.policy.take() {
            let permit = policy
                .circuit
                .as_deref()
                .map(|name| {
                    CircuitPermit::acquire(name).ok_or_else(|| {
                        timer.outcome = "circuit_open";
                        format!("HTTP.request() circuit \"{name}\" is open")
                    })
                })
                .transpose()?;
            let deadline = tokio::time::Instant::now() + policy.deadline;
            let mut rejected_url = false;
            let result = tokio::time::timeout_at(deadline, async {
                // URL screening may block on DNS. Keep it inside the same
                // budget, off the runtime thread, before sending any bytes.
                let url = self.url.clone();
                if let Err(error) =
                    tokio::task::spawn_blocking(move || super::validate_url_for_ssrf(&url))
                        .await
                        .map_err(|e| format!("HTTP URL validation interrupted: {e}"))?
                {
                    rejected_url = true;
                    return Err(error);
                }
                self.attempts(builder, logged, &policy, permit.as_ref(), deadline)
                    .await
            })
            .await;
            let result = match result {
                Ok(reply) => {
                    timer.outcome = if rejected_url {
                        "invalid_url"
                    } else {
                        reply_outcome(&reply)
                    };
                    reply
                }
                Err(_) => {
                    timer.outcome = "deadline";
                    Err("HTTP.request() deadline exceeded".into())
                }
            };
            if let Some(permit) = permit {
                if rejected_url {
                    permit.cancel();
                    return result;
                }
                permit.finish(result.as_ref().is_ok_and(|(status, _, _)| {
                    !status.is_server_error() && !matches!(status.as_u16(), 408 | 429)
                }));
            }
            return result;
        }
        #[cfg(target_arch = "wasm32")]
        if self.policy.is_some() {
            return Err("HTTP.request() resilience requires the native runtime".into());
        }
        let response = self.send(builder, logged).await;
        let result = self.finish(response, logged).await;
        timer.outcome = reply_outcome(&result);
        result
    }

    async fn send(
        &self,
        builder: reqwest::RequestBuilder,
        logged: bool,
    ) -> reqwest::Result<reqwest::Response> {
        if logged {
            send_logged_raw(&self.method, &self.url, builder).await
        } else {
            builder.send_measured(&self.method, &self.url).await
        }
    }

    async fn finish(
        &self,
        response: reqwest::Result<reqwest::Response>,
        logged: bool,
    ) -> Result<Reply, String> {
        let mut response = response.map_err(|e| {
            let error = describe_request_error(&e);
            if logged {
                error
            } else {
                format!("HTTP request failed: {error}")
            }
        })?;
        let status = response.status();
        let headers = std::mem::take(response.headers_mut());
        let body = read_response_body(response, self.mode).await?;
        Ok((status, headers, body))
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn attempts(
        &self,
        mut builder: reqwest::RequestBuilder,
        logged: bool,
        policy: &Policy,
        permit: Option<&CircuitPermit>,
        deadline: tokio::time::Instant,
    ) -> Result<Reply, String> {
        for index in 0..policy.attempts {
            if tokio::time::Instant::now() >= deadline {
                return Err("HTTP.request() deadline exceeded".into());
            }
            let next = if index + 1 < policy.attempts {
                builder.try_clone()
            } else {
                None
            };
            let response = self.send(builder, logged).await;
            let Some(retry) = next else {
                return self.finish(response, logged).await;
            };
            let minimum = match &response {
                Ok(resp) if matches!(resp.status().as_u16(), 408 | 429 | 502..=504) => {
                    retry_after(resp.headers())
                }
                Err(e) if e.is_timeout() || e.is_connect() => Some(Duration::ZERO),
                _ => None,
            };
            let Some(minimum) = minimum else {
                return self.finish(response, logged).await;
            };
            // Equal jitter avoids synchronized retries. A server-specified
            // delay is a floor, never shortened to fit a caller's budget.
            let delay = minimum
                .max((policy.base_delay * (1 << index)).mul_f64(0.5 + rand::random::<f64>() * 0.5));
            if delay >= deadline.saturating_duration_since(tokio::time::Instant::now())
                || permit.is_some_and(|p| !p.can_retry())
            {
                return self.finish(response, logged).await;
            }
            drop(response);
            tokio::time::sleep(delay).await;
            if permit.is_some_and(|p| !p.can_retry()) {
                return Err("HTTP.request() circuit opened during retry".into());
            }
            builder = retry;
        }
        unreachable!("at least one attempt and the final one always returns")
    }
}

/// A missing header allows backoff. An unparseable one stops retries.
#[cfg(not(target_arch = "wasm32"))]
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let Some(value) = headers.get(reqwest::header::RETRY_AFTER) else {
        return Some(Duration::ZERO);
    };
    let value = value.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    Some(
        (date.with_timezone(&chrono::Utc) - chrono::Utc::now())
            .to_std()
            .unwrap_or_default(),
    )
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn retry_after_distinguishes_missing_seconds_dates_and_invalid_values() {
        let mut headers = HeaderMap::new();
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
        for (text, expected) in [
            ("12", Some(Duration::from_secs(12))),
            ("Sun, 06 Nov 1994 08:49:37 GMT", Some(Duration::ZERO)),
            ("later", None),
        ] {
            headers.insert("retry-after", text.parse().unwrap());
            assert_eq!(retry_after(&headers), expected);
        }
    }
}
