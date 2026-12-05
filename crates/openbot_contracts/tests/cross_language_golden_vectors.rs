//! Lean CI smoke tests for `openbot_contracts` cross-language deterministic hashing.

use openbot_contracts::avatar::fnv1a_utf16_32;
use openbot_contracts::limits::utf16_len;

#[test]
fn cross_language_golden_vectors_smoke() {
    assert_eq!(utf16_len("Fabushi"), 7);
    assert_eq!(utf16_len("🚀"), 2);
    assert_ne!(fnv1a_utf16_32("alpha"), fnv1a_utf16_32("beta"));
}
