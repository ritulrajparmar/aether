//! Bounded in-memory ring of engine log lines (stdout + stderr), so pipes are always drained.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct LogRing {
    inner: Arc<Mutex<VecDeque<String>>>,
    cap: usize,
}

impl LogRing {
    pub fn new(cap: usize) -> Self {
        LogRing {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(cap.min(4096)))),
            cap,
        }
    }

    pub fn push(&self, line: String) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() == self.cap {
            g.pop_front();
        }
        g.push_back(line);
    }

    pub fn tail(&self, n: usize) -> Vec<String> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let skip = g.len().saturating_sub(n);
        g.iter().skip(skip).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bounded() {
        let r = super::LogRing::new(3);
        for i in 0..5 {
            r.push(i.to_string());
        }
        assert_eq!(r.tail(10), vec!["2", "3", "4"]);
        assert_eq!(r.tail(1), vec!["4"]);
    }
}
