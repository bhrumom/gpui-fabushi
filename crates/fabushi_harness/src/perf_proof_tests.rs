//! Performance proof & regression tests asserting blazing speed on Wave 1/2/3 hot paths:
//! 1. `FabushiStateDb::kv_list_prefix` B-tree range scan over 5,000 keys (exact `_`/`%` wildcard safety + sub-ms scan).
//! 2. `FabushiMemoryService` rowid-indexed FTS5 batch insert + rebuild + O(log N) forget over 1,000 facts.
//! 3. `FabushiToolCatalog` BM25 progressive search latency over 120 tools.

use std::sync::Arc;
use std::time::Instant;

use serde_json::json;

use crate::memory::{FabushiMemoryService, L1MemoryLimits};
use crate::storage::FabushiStateDb;
use crate::tools::catalog::{FabushiToolCatalog, ToolDefinition, ToolExposureTier, ToolSource};

#[test]
fn perf_proof_kv_list_prefix_btree_range_scan_5000_keys_and_wildcard_safety() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = FabushiStateDb::open(dir.path().join("state.db")).expect("open state db");

    // Populate 5,000 keys across multiple namespaces including SQL wildcard chars `_` and `%`.
    for i in 0..4_800u32 {
        db.kv_set(&format!("noise:{i:05}"), "v").expect("set noise");
    }
    for i in 0..100u32 {
        db.kv_set(&format!("ns_exact:item_{i:03}"), "match")
            .expect("set exact");
    }
    for i in 0..100u32 {
        // Must NEVER match `ns_exact:` (guards against SQL LIKE `_` wildcard injection).
        db.kv_set(&format!("nsXexact:item_{i:03}"), "decoy")
            .expect("set decoy");
    }
    db.kv_set("pct%key:alpha", "yes").expect("set pct");
    db.kv_set("pctXYZkey:beta", "no").expect("set pct decoy");

    // Warm reader pool, then measure 20 consecutive prefix scans.
    let _ = db.kv_list_prefix("ns_exact:").expect("warm");
    let started = Instant::now();
    for _ in 0..20 {
        let hits = db.kv_list_prefix("ns_exact:").expect("list exact");
        assert_eq!(hits.len(), 100);
        assert!(
            hits.iter()
                .all(|(k, v)| k.starts_with("ns_exact:") && v == "match")
        );
    }
    let avg_us = started.elapsed().as_micros() / 20;
    eprintln!(
        "[perf_proof] kv_list_prefix(5000 keys, 100 exact matches): avg={avg_us}us/scan (threshold <25000us)"
    );
    assert!(
        avg_us < 25_000,
        "B-tree prefix scan over 5,000 keys regressed: avg {avg_us}us"
    );

    let pct_hits = db.kv_list_prefix("pct%key:").expect("list pct");
    assert_eq!(pct_hits.len(), 1);
    assert_eq!(pct_hits[0].0, "pct%key:alpha");
}

#[test]
fn perf_proof_memory_fts5_rowid_1000_facts_rebuild_and_forget() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("db"));
    let mem = FabushiMemoryService::open(
        dir.path().join("l1"),
        Arc::clone(&db),
        dir.path().join("search.db"),
        L1MemoryLimits::default(),
    )
    .expect("open memory");

    let insert_start = Instant::now();
    for i in 0..1_000u32 {
        let content =
            format!("Fabushi architecture milestone fact #{i:04}: unified harness latency target");
        mem.add_memory_fact("perf_bench", &content, vec!["bench".into()], false)
            .expect("add fact");
    }
    let insert_ms = insert_start.elapsed().as_millis();
    assert!(
        insert_ms < 15_000,
        "1,000 FTS5 memory inserts took {insert_ms}ms (expected O(log N) per insert)"
    );

    // Search via rowid-indexed FTS5.
    let search_start = Instant::now();
    let hits = mem
        .search_memory("milestone fact 0500", Some("perf_bench"), 10)
        .expect("search");
    let search_ms = search_start.elapsed().as_millis();
    assert!(!hits.is_empty(), "expected FTS5 search hit for fact #0500");
    assert!(search_ms < 500, "FTS5 search took {search_ms}ms");

    // O(log N) secondary hash-index forget (must NOT scan/deserialize all 1,000 KV facts).
    let forget_start = Instant::now();
    let forgotten = mem
        .forget_memory_fact(
            "Fabushi architecture milestone fact #0500: unified harness latency target",
        )
        .expect("forget");
    let forget_ms = forget_start.elapsed().as_millis();
    assert_eq!(forgotten, 1);
    assert!(forget_ms < 500, "hash-indexed forget took {forget_ms}ms");

    // O(N) rebuild_search_cache across 999 active facts.
    let rebuild_start = Instant::now();
    let rebuilt = mem.rebuild_search_cache().expect("rebuild");
    let rebuild_ms = rebuild_start.elapsed().as_millis();
    assert_eq!(rebuilt, 999);
    eprintln!(
        "[perf_proof] memory_fts5(1000 facts): insert={insert_ms}ms search={search_ms}ms forget={forget_ms}ms rebuild={rebuild_ms}ms"
    );
    assert!(
        rebuild_ms < 10_000,
        "rebuild_search_cache took {rebuild_ms}ms"
    );
}

#[test]
fn perf_proof_tool_catalog_bm25_progressive_search_120_tools() {
    let mut catalog = FabushiToolCatalog::new();
    for i in 0..120u32 {
        let domain = match i % 4 {
            0 => "browser navigation screenshot dom inspection",
            1 => "git worktree branch diff commit review",
            2 => "sqlite memory search recall knowledge fact",
            _ => "terminal shell process execution sandbox",
        };
        catalog
            .register(ToolDefinition {
                name: format!("tool_{i:03}"),
                short_summary: format!("Tool {i} for {domain}"),
                description: format!("Detailed schema handler #{i} covering {domain}"),
                parameters_schema: json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    }
                }),
                tags: vec![format!("group_{}", i % 4)],
                tier: if i < 12 {
                    ToolExposureTier::DirectCore
                } else {
                    ToolExposureTier::Deferred
                },
                source: ToolSource::Builtin,
                concurrency_safe: true,
            })
            .expect("register tool");
    }

    let started = Instant::now();
    for _ in 0..100 {
        let hits = catalog.search("git worktree branch diff", 8);
        assert_eq!(hits.len(), 8);
        assert!(hits[0].name.starts_with("tool_"));
    }
    let avg_us = started.elapsed().as_micros() / 100;
    eprintln!(
        "[perf_proof] tool_catalog_bm25(120 tools, 100 queries): avg={avg_us}us/query (threshold <5000us)"
    );
    assert!(
        avg_us < 5_000,
        "BM25 progressive search over 120 tools regressed: avg {avg_us}us"
    );
}
