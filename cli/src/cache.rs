//! The 0.6 cache seam: `Store` and `NoStore`, nothing else.
//!
//! Lane G. Only the trait and the do-nothing store exist in 0.5.0 (nothing is cached, so nothing can go stale).
//! The rules for the real store are in spec section 9; do not implement them in 0.5.0.
#![allow(dead_code)] // skeleton: remove once the commands use it

/// A byte store keyed by text. Implemented by `NoStore` today and by a file cache in 0.6; consumed by the
/// commands (not yet).
pub trait Store {
    fn get(&self, key: &str) -> Option<Vec<u8>>;
    fn put(&self, key: &str, v: &[u8]);
}

/// The store wired in 0.5.0: remembers nothing.
pub struct NoStore;

impl Store for NoStore {
    fn get(&self, _key: &str) -> Option<Vec<u8>> { None }
    fn put(&self, _key: &str, _v: &[u8]) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_store_forgets() {
        NoStore.put("k", b"v");
        assert_eq!(NoStore.get("k"), None);
    }
}
