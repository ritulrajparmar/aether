//! `prompt_cache_miss` (HANDOFF.md Phase 1 item 5): a request that starts with a prompt the same
//! client sent to the same model within the window, but got less than half of that prompt from
//! the engine's cache (F-39: a repeat or a continuation normally reuses all of it; an unload,
//! idle sleep or slot eviction drops it).
//!
//! A prompt is fingerprinted as a hash chain over its messages: `h_k` covers the request's
//! tools/system header and its first `k` messages. Each request remembers its full-prompt hash
//! `h_n` with its `prompt_tokens`; a later request "starts with" it when one of its own `h_k`
//! equals that hash. Anything a client re-serializes differently simply doesn't match, so the
//! signal errs towards silence.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Earlier prompts below this size are cheap to recompute: no warning.
pub const MIN_PROMPT_TOKENS: i64 = 256;
/// Remembered prompts per (client, model).
const PER_KEY: usize = 256;
/// (client, model) pairs remembered.
const MAX_KEYS: usize = 1024;

type Hash = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefixKeys {
    /// `h_1 ..= h_n`; the last one is the whole prompt.
    hashes: Vec<Hash>,
}

impl PrefixKeys {
    /// Fingerprint a Chat Completions, Messages or Responses request. `None` for other APIs or
    /// a request without messages.
    pub fn from_request(path: &str, body: &Value) -> Option<PrefixKeys> {
        let (header, items): (Vec<&Value>, Vec<Value>) = match path {
            "/v1/chat/completions" => (vec![&body["tools"]], body["messages"].as_array()?.clone()),
            "/v1/messages" => (
                vec![&body["tools"], &body["system"]],
                body["messages"].as_array()?.clone(),
            ),
            "/v1/responses" => {
                let items = match &body["input"] {
                    Value::Array(a) => a.clone(),
                    s @ Value::String(_) => vec![s.clone()],
                    _ => return None,
                };
                (vec![&body["tools"], &body["instructions"]], items)
            }
            _ => return None,
        };
        if items.is_empty() {
            return None;
        }
        let mut h = Sha256::new();
        h.update(b"aether-prefix-v1\0");
        h.update(path.as_bytes());
        for v in header {
            h.update(b"\0");
            h.update(v.to_string().as_bytes());
        }
        let mut prev: Hash = h.finalize().into();
        let mut hashes = Vec::with_capacity(items.len());
        for item in &items {
            let mut h = Sha256::new();
            h.update(prev);
            h.update(item.to_string().as_bytes());
            prev = h.finalize().into();
            hashes.push(prev);
        }
        Some(PrefixKeys { hashes })
    }

    fn full(&self) -> Hash {
        *self.hashes.last().expect("non-empty by construction")
    }
}

struct Seen {
    full: Hash,
    prompt_tokens: i64,
    at: Instant,
}

pub struct CacheTracker {
    window: Duration,
    seen: Mutex<HashMap<(String, String), VecDeque<Seen>>>,
}

impl CacheTracker {
    pub fn new(window: Duration) -> Self {
        CacheTracker {
            window,
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// Check one finished request and remember its prompt. Returns true for a cache miss:
    /// it starts with a prompt of ≥ `MIN_PROMPT_TOKENS` seen within the window for the same
    /// client and model, and `cached_tokens` is known and below half of that prompt.
    pub fn check(
        &self,
        client: &str,
        model: &str,
        keys: &PrefixKeys,
        prompt_tokens: Option<i64>,
        cached_tokens: Option<i64>,
        now: Instant,
    ) -> bool {
        // Never held across .await: this is synchronous.
        let mut all = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let window = self.window;
        all.retain(|_, q| {
            q.retain(|s| now.saturating_duration_since(s.at) <= window);
            !q.is_empty()
        });
        let key = (client.to_string(), model.to_string());
        let expected = all.get(&key).and_then(|q| {
            q.iter()
                .filter(|s| keys.hashes.contains(&s.full))
                .map(|s| s.prompt_tokens)
                .max()
        });
        let miss = matches!(
            (expected, cached_tokens),
            (Some(e), Some(c)) if e >= MIN_PROMPT_TOKENS && c.saturating_mul(2) < e
        );
        if let Some(p) = prompt_tokens {
            if !all.contains_key(&key) && all.len() >= MAX_KEYS {
                return miss; // full: stop learning new pairs rather than grow without bound
            }
            let q = all.entry(key).or_default();
            let full = keys.full();
            q.retain(|s| s.full != full);
            if q.len() >= PER_KEY {
                q.pop_front();
            }
            q.push_back(Seen {
                full,
                prompt_tokens: p,
                at: now,
            });
        }
        miss
    }
}
