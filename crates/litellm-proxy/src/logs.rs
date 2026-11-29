use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Mutex;

/// One completed request (success or failure), kept in a bounded ring
/// buffer for the /spend/logs admin endpoint. Mirrors litellm's spend logs.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct RequestLog {
    pub request_id: String,
    pub timestamp: u64,
    pub key: String,
    pub key_alias: Option<String>,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cost: f64,
    pub status: u16,
    pub duration_ms: u64,
    pub stream: bool,
}

pub const DEFAULT_LOG_CAPACITY: usize = 1000;

#[derive(Debug)]
pub struct LogStore {
    logs: Mutex<VecDeque<RequestLog>>,
    capacity: usize,
}

impl LogStore {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_LOG_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            logs: Mutex::new(VecDeque::with_capacity(capacity.min(1024))),
            capacity: capacity.max(1),
        }
    }

    pub fn record(&self, log: RequestLog) {
        let mut q = self.logs.lock().unwrap();
        if q.len() >= self.capacity {
            q.pop_front();
        }
        q.push_back(log);
    }

    /// Most recent first.
    pub fn recent(&self, limit: usize) -> Vec<RequestLog> {
        let q = self.logs.lock().unwrap();
        q.iter()
            .rev()
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.logs.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for LogStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(id: u32) -> RequestLog {
        RequestLog {
            request_id: format!("r{id}"),
            timestamp: id as u64,
            key: format!("sk-{id}"),
            key_alias: Some(format!("alias-{id}")),
            model: "gpt-4o".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            cost: 0.001,
            status: 200,
            duration_ms: 42,
            stream: false,
        }
    }

    #[test]
    fn stores_and_returns_most_recent_first() {
        let s = LogStore::new();
        s.record(log(1));
        s.record(log(2));
        s.record(log(3));
        assert_eq!(s.len(), 3);
        let recent = s.recent(10);
        assert_eq!(recent[0].request_id, "r3");
        assert_eq!(recent[2].request_id, "r1");
    }

    #[test]
    fn respects_limit() {
        let s = LogStore::new();
        for i in 0..10 {
            s.record(log(i));
        }
        assert_eq!(s.recent(3).len(), 3);
        assert_eq!(s.recent(3)[0].request_id, "r9");
    }

    #[test]
    fn capacity_evicts_oldest() {
        let s = LogStore::with_capacity(3);
        for i in 0..10 {
            s.record(log(i));
        }
        assert_eq!(s.len(), 3);
        let recent = s.recent(10);
        assert_eq!(recent[0].request_id, "r9");
        assert_eq!(recent[2].request_id, "r7", "oldest beyond capacity evicted");
    }

    #[test]
    fn zero_capacity_still_keeps_one() {
        let s = LogStore::with_capacity(0);
        s.record(log(1));
        s.record(log(2));
        assert_eq!(s.len(), 1);
        assert_eq!(s.recent(1)[0].request_id, "r2");
    }

    #[test]
    fn empty_store() {
        let s = LogStore::new();
        assert!(s.is_empty());
        assert!(s.recent(5).is_empty());
    }
}
