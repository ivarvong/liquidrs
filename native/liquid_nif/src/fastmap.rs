//! FxHash-backed collection type aliases and constructors.
//!
//! Provides [`IndexMap`] (insertion-ordered) and [`HashMap`] (unordered) types
//! backed by Rust's FxHash algorithm, which is significantly faster than the
//! default SipHash for short keys typical in Liquid templates. All hash map
//! construction in the engine goes through these helpers.

/// Insertion-order-preserving map with FxHash, matching Ruby's Hash semantics.
pub type IndexMap<K, V> = indexmap::IndexMap<K, V, rustc_hash::FxBuildHasher>;
/// Unordered hash map with FxHash for fast key lookup.
pub type HashMap<K, V> = rustc_hash::FxHashMap<K, V>;

#[inline]
pub fn new_index_map<K, V>() -> IndexMap<K, V> {
    indexmap::IndexMap::with_hasher(rustc_hash::FxBuildHasher)
}

#[inline]
pub fn with_capacity_index_map<K, V>(capacity: usize) -> IndexMap<K, V> {
    indexmap::IndexMap::with_capacity_and_hasher(capacity, rustc_hash::FxBuildHasher)
}

#[inline]
pub fn new_hash_map<K, V>() -> HashMap<K, V> {
    rustc_hash::FxHashMap::with_hasher(rustc_hash::FxBuildHasher)
}

#[inline]
pub fn with_capacity_hash_map<K, V>(capacity: usize) -> HashMap<K, V> {
    rustc_hash::FxHashMap::with_capacity_and_hasher(capacity, rustc_hash::FxBuildHasher)
}
