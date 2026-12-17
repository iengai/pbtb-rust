//! Drops messages already seen, so redundant connections to one stream
//! record each message once.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashSet, VecDeque};
use std::hash::{Hash, Hasher};

/// The last `cap` keys seen.
pub struct Recent {
    cap: usize,
    order: VecDeque<u64>,
    seen: HashSet<u64>,
}

impl Recent {
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            order: VecDeque::with_capacity(cap),
            seen: HashSet::with_capacity(cap),
        }
    }

    /// Whether `key` is new; a new key is remembered until `cap` newer keys
    /// arrive.
    pub fn first(&mut self, key: &str) -> bool {
        let mut h = DefaultHasher::new();
        key.hash(&mut h);
        let h = h.finish();
        if !self.seen.insert(h) {
            return false;
        }
        self.order.push_back(h);
        if self.order.len() > self.cap
            && let Some(old) = self.order.pop_front()
        {
            self.seen.remove(&old);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_are_dropped_until_they_age_out() {
        let mut r = Recent::new(2);
        assert!(r.first("a"));
        assert!(!r.first("a"));
        assert!(r.first("b"));
        assert!(r.first("c"));
        assert!(r.first("a"), "a aged out after two newer keys");
        assert!(!r.first("c"));
    }
}
