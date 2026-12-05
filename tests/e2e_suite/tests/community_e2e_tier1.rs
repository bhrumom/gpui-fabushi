//! Fabushi Community E2E — Starter Dataset & Identity Trust Scoring.

use gpui_telegram_community::{build_starter_dataset, compute_trust_score, extract_entities};

#[test]
fn community_starter_dataset_and_entity_extraction_smoke() {
    let now_ms = 1_770_000_000_000_i64;
    let dataset = build_starter_dataset(now_ms);
    assert!(!dataset.posts.is_empty());
    assert!(!dataset.actors.is_empty());
    let score = compute_trust_score(&dataset.actors[0], now_ms);
    assert!(score.is_finite());
    let entities = extract_entities("Hello @alice #fabushi https://example.com");
    assert!(!entities.hashtags.is_empty());
}
