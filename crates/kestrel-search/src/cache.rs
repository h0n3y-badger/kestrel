//! A small in-memory TTL cache with oldest-first eviction.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Ttl<V: Clone> {
    inner: Mutex<Inner<V>>,
    cap: usize,
    ttl: Duration,
}

struct Inner<V> {
    map: HashMap<String, (Instant, V)>,
    order: VecDeque<String>,
}

impl<V: Clone> Ttl<V> {
    pub fn new(cap: usize, ttl: Duration) -> Self {
        Self { inner: Mutex::new(Inner { map: HashMap::new(), order: VecDeque::new() }), cap, ttl }
    }

    pub fn get(&self, key: &str) -> Option<V> {
        if self.cap == 0 || self.ttl.is_zero() {
            return None;
        }
        let mut g = self.inner.lock().unwrap();
        match g.map.get(key) {
            Some((t, v)) if t.elapsed() < self.ttl => Some(v.clone()),
            Some(_) => {
                g.map.remove(key);
                None
            }
            None => None,
        }
    }

    pub fn put(&self, key: String, v: V) {
        if self.cap == 0 || self.ttl.is_zero() {
            return;
        }
        let mut g = self.inner.lock().unwrap();
        if g.map.insert(key.clone(), (Instant::now(), v)).is_none() {
            g.order.push_back(key);
        }
        while g.map.len() > self.cap {
            let Some(old) = g.order.pop_front() else { break };
            g.map.remove(&old);
        }
        // Keys replaced or expired leave stale entries in `order`; trim them.
        if g.order.len() > self.cap * 2 {
            let Inner { map, order } = &mut *g;
            order.retain(|k| map.contains_key(k));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_oldest_and_expires() {
        let c = Ttl::new(2, Duration::from_secs(60));
        c.put("a".into(), 1);
        c.put("b".into(), 2);
        c.put("c".into(), 3);
        assert_eq!(c.get("a"), None);
        assert_eq!(c.get("c"), Some(3));
        let z = Ttl::new(2, Duration::from_millis(1));
        z.put("a".into(), 1);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(z.get("a"), None);
    }
}
