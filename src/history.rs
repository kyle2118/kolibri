//! Send history: every request sent this session, as it was sent, with its
//! outcome. Kept in memory only (not saved), newest last, capped at `MAX`.

use crate::model::{Method, Request};
use std::time::{Duration, Instant};

/// Entries kept; the oldest are dropped first.
pub const MAX: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Pending,
    Done { status: u16, reason: String, elapsed: Duration, size: usize },
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// Unique per entry (ids of requests repeat).
    pub seq: u64,
    pub at: Instant,
    /// The tab/request it was sent from (may since have been deleted).
    pub request_id: u64,
    /// The request exactly as it was when sent.
    pub request: Request,
    /// `curl` command for it, or why one couldn't be made.
    pub curl: Result<String, String>,
    pub outcome: Outcome,
}

impl Entry {
    pub fn method(&self) -> Method {
        self.request.method
    }

    /// Case-insensitive match on method, name, URL and status code.
    pub fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        let status = match &self.outcome {
            Outcome::Done { status, .. } => status.to_string(),
            Outcome::Failed(_) => "error".to_owned(),
            Outcome::Cancelled => "cancelled".to_owned(),
            Outcome::Pending => String::new(),
        };
        [self.method().as_str(), &self.request.name, &self.request.url, &status]
            .iter()
            .any(|s| s.to_lowercase().contains(&q))
    }
}

#[derive(Default)]
pub struct History {
    pub entries: Vec<Entry>,
    next_seq: u64,
}

impl History {
    /// Record a send that just started. Returns the entry's `seq`.
    pub fn start(&mut self, request: &Request) -> u64 {
        self.next_seq += 1;
        let seq = self.next_seq;
        // A request still pending from this tab was cancelled to send again.
        for e in self.entries.iter_mut().rev() {
            if e.request_id == request.id && e.outcome == Outcome::Pending {
                e.outcome = Outcome::Cancelled;
            }
        }
        self.entries.push(Entry {
            seq,
            at: Instant::now(),
            request_id: request.id,
            request: request.clone(),
            curl: crate::curl::to_curl(request),
            outcome: Outcome::Pending,
        });
        if self.entries.len() > MAX {
            let extra = self.entries.len() - MAX;
            self.entries.drain(..extra);
        }
        seq
    }

    /// Set the outcome of the pending send from request `id`.
    pub fn finish(&mut self, id: u64, outcome: Outcome) {
        if let Some(e) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.request_id == id && e.outcome == Outcome::Pending)
        {
            e.outcome = outcome;
        }
    }

    /// Mark pending entries whose request is no longer in flight as cancelled.
    pub fn cancel_missing(&mut self, in_flight: impl Fn(u64) -> bool) {
        for e in &mut self.entries {
            if e.outcome == Outcome::Pending && !in_flight(e.request_id) {
                e.outcome = Outcome::Cancelled;
            }
        }
    }

    /// Remove everything except sends still in flight.
    pub fn clear(&mut self) {
        self.entries.retain(|e| e.outcome == Outcome::Pending);
    }

    /// Response times and status codes of the last `n` completed sends of
    /// request `id`, oldest first.
    pub fn times(&self, id: u64, n: usize) -> Vec<(Duration, u16)> {
        let mut out: Vec<_> = self
            .entries
            .iter()
            .rev()
            .filter(|e| e.request_id == id)
            .filter_map(|e| match &e.outcome {
                Outcome::Done { elapsed, status, .. } => Some((*elapsed, *status)),
                _ => None,
            })
            .take(n)
            .collect();
        out.reverse();
        out
    }

    pub fn get(&self, seq: u64) -> Option<&Entry> {
        self.entries.iter().find(|e| e.seq == seq)
    }
}

/// "now", "12s", "4m", "2h", "3d".
pub fn ago(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=4 => "now".to_owned(),
        5..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: u64, method: Method, url: &str) -> Request {
        Request { id, name: format!("Req {id}"), method, url: url.into(), ..Default::default() }
    }

    #[test]
    fn records_and_finishes_sends() {
        let mut h = History::default();
        let a = h.start(&req(1, Method::GET, "https://a.test/users"));
        let b = h.start(&req(2, Method::POST, "https://a.test/orders"));
        assert_ne!(a, b);
        assert!(h.get(a).unwrap().curl.as_ref().unwrap().starts_with("curl 'https://a.test/users'"));
        let done = Outcome::Done { status: 201, reason: "Created".into(), elapsed: Duration::from_millis(5), size: 2 };
        h.finish(2, done.clone());
        assert_eq!(h.get(b).unwrap().outcome, done);
        assert_eq!(h.get(a).unwrap().outcome, Outcome::Pending);
        // Request 1 stopped being in flight (cancelled or closed).
        h.cancel_missing(|id| id == 2);
        assert_eq!(h.get(a).unwrap().outcome, Outcome::Cancelled);
    }

    #[test]
    fn sending_again_cancels_the_pending_one() {
        let mut h = History::default();
        let a = h.start(&req(1, Method::GET, "a.test"));
        let b = h.start(&req(1, Method::GET, "a.test"));
        assert_eq!(h.get(a).unwrap().outcome, Outcome::Cancelled);
        assert_eq!(h.get(b).unwrap().outcome, Outcome::Pending);
        h.clear();
        assert_eq!(h.entries.len(), 1);
    }

    #[test]
    fn keeps_at_most_max() {
        let mut h = History::default();
        for i in 0..MAX as u64 + 5 {
            h.start(&req(i, Method::GET, "a.test"));
        }
        assert_eq!(h.entries.len(), MAX);
        assert_eq!(h.entries[0].request_id, 5);
    }

    #[test]
    fn filters_by_method_url_and_status() {
        let mut h = History::default();
        h.start(&req(1, Method::DELETE, "https://a.test/users/7"));
        h.finish(1, Outcome::Done { status: 404, reason: String::new(), elapsed: Duration::ZERO, size: 0 });
        let e = &h.entries[0];
        assert!(e.matches("delete"));
        assert!(e.matches("users/7"));
        assert!(e.matches("404"));
        assert!(e.matches(""));
        assert!(!e.matches("orders"));
    }

    #[test]
    fn times_are_per_request_and_oldest_first() {
        let mut h = History::default();
        let done = |ms| Outcome::Done { status: 200, reason: String::new(), elapsed: Duration::from_millis(ms), size: 0 };
        for ms in [10, 20, 30] {
            h.start(&req(1, Method::GET, "a.test"));
            h.finish(1, done(ms));
            h.start(&req(2, Method::GET, "b.test"));
            h.finish(2, done(ms + 100));
        }
        h.start(&req(1, Method::GET, "a.test"));
        h.finish(1, Outcome::Failed("x".into()));
        let ms = |v: Vec<(Duration, u16)>| v.iter().map(|t| t.0.as_millis()).collect::<Vec<_>>();
        assert_eq!(ms(h.times(1, 20)), [10, 20, 30]);
        assert_eq!(ms(h.times(1, 2)), [20, 30]);
        assert_eq!(ms(h.times(2, 20)), [110, 120, 130]);
    }

    #[test]
    fn formats_ages() {
        assert_eq!(ago(Duration::from_secs(2)), "now");
        assert_eq!(ago(Duration::from_secs(42)), "42s");
        assert_eq!(ago(Duration::from_secs(150)), "2m");
        assert_eq!(ago(Duration::from_secs(7300)), "2h");
    }
}
