//! Embedding generation and vector similarity search.
//!
//! The embedding API is feature-gated behind `embedding` (enabled by default).
//! Configure via environment:
//!   SOLI_EMBEDDING_API_KEY=sk-...
//!   SOLI_EMBEDDING_URL=https://api.openai.com/v1/embeddings (default)
//!   SOLI_EMBEDDING_MODEL=text-embedding-3-small (default)
//!   SOLI_EMBEDDING_TIMEOUT_SECS=60 (per-request timeout; bounds a hung endpoint)

/// Overall timeout for a single embedding HTTP call. Without this a slow or
/// unresponsive endpoint (wrong `SOLI_EMBEDDING_URL`, a proxy that accepts the
/// connection but never replies, a stalled local model server) would hang
/// `soli graph build` forever — the request has no other deadline. Override
/// with `SOLI_EMBEDDING_TIMEOUT_SECS`; `0` or unset falls back to 60s.
#[cfg(feature = "embedding")]
fn embedding_timeout() -> std::time::Duration {
    let secs = crate::platform::env::var("SOLI_EMBEDDING_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(60);
    std::time::Duration::from_secs(secs)
}

/// The API key goes to the embeddings endpoint with every call: not over
/// plain http to another machine (said once, then the calls are skipped).
#[cfg(feature = "embedding")]
fn embedding_endpoint_allowed(url: &str) -> bool {
    match crate::platform::credential_may_travel_to(url, "embeddings") {
        Ok(()) => true,
        Err(message) => {
            static WARNED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                eprintln!("[soli] {message}");
            }
            false
        }
    }
}

/// Generate an embedding vector for the given text by calling an external API.
/// Returns None if embedding API is not configured or the call fails.
#[cfg(feature = "embedding")]
pub fn generate_embedding(text: &str) -> Option<Vec<f64>> {
    let api_key = crate::platform::env::var("SOLI_EMBEDDING_API_KEY").ok()?;
    let url = crate::platform::env::var("SOLI_EMBEDDING_URL")
        .unwrap_or_else(|_| "https://api.openai.com/v1/embeddings".to_string());
    let model = crate::platform::env::var("SOLI_EMBEDDING_MODEL")
        .unwrap_or_else(|_| "text-embedding-3-small".to_string());
    if !embedding_endpoint_allowed(&url) {
        return None;
    }

    let body = serde_json::json!({
        "input": text,
        "model": model,
    });

    let timeout = embedding_timeout();
    let json: serde_json::Value = crate::platform::coop::run_blocking(move || {
        let response = ureq::post(&url)
            .timeout(timeout)
            .set("Authorization", &format!("Bearer {}", api_key))
            .set("Content-Type", "application/json")
            .send_json(&body)
            .ok()?;
        response.into_json().ok()
    })?;
    let embedding = json["data"][0]["embedding"]
        .as_array()?
        .iter()
        .filter_map(|v| v.as_f64())
        .collect::<Vec<f64>>();

    if embedding.is_empty() {
        None
    } else {
        Some(embedding)
    }
}

#[cfg(not(feature = "embedding"))]
pub fn generate_embedding(_text: &str) -> Option<Vec<f64>> {
    None
}

/// Embed several texts in a single `/v1/embeddings` request (the API accepts an
/// array `input`). Much faster than N calls to `generate_embedding` when
/// back-filling embeddings over an existing collection. Returns one vector per
/// input, in input order; `None` if not configured or the call fails.
#[cfg(feature = "embedding")]
pub fn generate_embeddings_batch(texts: &[String]) -> Option<Vec<Vec<f64>>> {
    if texts.is_empty() {
        return Some(Vec::new());
    }

    let api_key = crate::platform::env::var("SOLI_EMBEDDING_API_KEY").ok()?;
    let url = crate::platform::env::var("SOLI_EMBEDDING_URL")
        .unwrap_or_else(|_| "https://api.openai.com/v1/embeddings".to_string());
    let model = crate::platform::env::var("SOLI_EMBEDDING_MODEL")
        .unwrap_or_else(|_| "text-embedding-3-small".to_string());
    if !embedding_endpoint_allowed(&url) {
        return None;
    }

    let body = serde_json::json!({
        "input": texts,
        "model": model,
    });

    let timeout = embedding_timeout();
    let json: serde_json::Value = crate::platform::coop::run_blocking(move || {
        let response = ureq::post(&url)
            .timeout(timeout)
            .set("Authorization", &format!("Bearer {}", api_key))
            .set("Content-Type", "application/json")
            .send_json(&body)
            .ok()?;
        response.into_json().ok()
    })?;
    let data = json["data"].as_array()?;

    // OpenAI returns each entry with an `index`; re-order by it so the result
    // aligns with the input even if the server returns them out of order.
    let mut indexed: Vec<(usize, Vec<f64>)> = Vec::with_capacity(data.len());
    for (position, item) in data.iter().enumerate() {
        let index = item["index"]
            .as_u64()
            .map(|n| n as usize)
            .unwrap_or(position);
        let vector: Vec<f64> = item["embedding"]
            .as_array()?
            .iter()
            .filter_map(|v| v.as_f64())
            .collect();
        indexed.push((index, vector));
    }
    indexed.sort_by_key(|(index, _)| *index);

    let vectors: Vec<Vec<f64>> = indexed.into_iter().map(|(_, vector)| vector).collect();
    if vectors.len() != texts.len() || vectors.iter().any(|v| v.is_empty()) {
        return None;
    }
    Some(vectors)
}

#[cfg(not(feature = "embedding"))]
pub fn generate_embeddings_batch(_texts: &[String]) -> Option<Vec<Vec<f64>>> {
    None
}

/// Compute cosine similarity between two vectors.
pub fn cosine_similarity(a: &[f64], b: &[f64]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f64 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm_a: f64 = a.iter().map(|x| x * x).sum::<f64>().sqrt();
    let norm_b: f64 = b.iter().map(|x| x * x).sum::<f64>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        0.0
    } else {
        dot / (norm_a * norm_b)
    }
}
