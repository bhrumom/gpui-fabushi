"""Tier 2 Module 8 — Zero-Telegram Static Purity (Class A + Class B), Rate-Limit, Preserved OpenBot/Apple/Ledger Negative Guards (9 tests)."""

from __future__ import annotations

from ..harness import RunContext, td_e2e_test
from ..harness.preserved_checks import (
    check_apple_creations_routes,
    check_cargo_lean_profiles,
    check_doc_prefixes,
    check_no_allow_dead_code_and_stubs,
    check_openbot_plush_assets,
    check_preserved_pub_consts,
    run_ledger_closure_readonly,
)
from ..harness.purity_scanner import scan_zero_telegram_purity


@td_e2e_test(
    "TEST-TD-T2-PURE-001", 2, ["TD-F72", "TD-F08"], "static",
    "Class A Zero-Telegram Purity: ZERO official Telegram DC IPs, api.telegram.org, dns/rtmp/cable/core/ads.telegram.org across all non-test files.",
)
def test_t2_pure_001_zero_telegram_class_a_infra_static(ctx: RunContext) -> None:
    res = scan_zero_telegram_purity(ctx.repo_root, include_class_a=True, include_secondary=False, include_class_b=False)
    hits = res["class_a_infra"]
    assert res["scanned_files"] >= 100
    assert len(hits) == 0, (
        f"Class A Telegram infra leaks ({len(hits)}): "
        + "; ".join(f"{h.rel_path}:{h.line_no} ({h.match})" for h in hits[:12])
    )


@td_e2e_test(
    "TEST-TD-T2-PURE-002", 2, ["TD-F72"], "static",
    "Class B Zero-Telegram Purity: ZERO generated t.me/ or telegram.org URLs outside the exact 13-file line-level incoming-parser allowlist.",
)
def test_t2_pure_002_zero_telegram_class_b_links_static(ctx: RunContext) -> None:
    res = scan_zero_telegram_purity(ctx.repo_root, include_class_a=False, include_secondary=False, include_class_b=True)
    hits = res["class_b_generated"]
    assert res["scanned_files"] >= 100
    assert len(hits) == 0, (
        f"Class B generated t.me/telegram.org leaks ({len(hits)}): "
        + "; ".join(f"{h.rel_path}:{h.line_no} ({h.match})" for h in hits[:12])
    )


@td_e2e_test(
    "TEST-TD-T2-PURE-003", 2, ["TD-F72", "TD-F08"], "static",
    "Zero plaintext DEFAULT_SERVER_URL='http://...', zero org.telegram.GPUI, zero telegram_official_bot, and zero stun.l.google.com.",
)
def test_t2_pure_003_zero_secondary_leaks_and_google_stun_static(ctx: RunContext) -> None:
    res = scan_zero_telegram_purity(ctx.repo_root, include_class_a=False, include_secondary=True, include_class_b=False)
    hits = res["class_a_secondary"]
    assert res["scanned_files"] >= 100
    assert len(hits) == 0, (
        f"Secondary purity violations ({len(hits)}): "
        + "; ".join(f"{h.rel_path}:{h.line_no} ({h.match})" for h in hits[:12])
    )


@td_e2e_test(
    "TEST-TD-T2-PURE-004", 2, ["TD-F72"], "live",
    "Production /ready strictly validates DB+Tantivy readiness and server withstands rapid invalid auth bursts without 5xx.",
)
def test_t2_pure_004_ready_probe_and_rate_limit_resilience(ctx: RunContext) -> None:
    ready = ctx.http.get("/ready").assert_status(200)
    assert len(ready.body) > 0
    statuses = []
    for _ in range(40):
        r = ctx.http.get("/api/v1/auth/me", bearer_token="invalid_burst_token")
        statuses.append(r.status)
    assert all(s in (401, 429) for s in statuses), f"Unexpected 5xx/200 during burst: {set(statuses)}"
    ctx.http.get("/health").assert_status(200)


@td_e2e_test(
    "TEST-TD-T2-PURE-005", 2, ["TD-F73"], "static",
    "Zero #![allow(dead_code)]/#![allow(unused)] in desktop src AND payments_checkout_process.rs has 0 timestamp_noop stubs.",
)
def test_t2_pure_005_zero_allow_dead_code_and_payments_stub_fixed_static(ctx: RunContext) -> None:
    res = check_no_allow_dead_code_and_stubs(ctx.repo_root)
    assert res["desktop_rs_scanned"] >= 50 and res["allow_offenders"] == 0
    assert res["payments_stub_fixed"] is True


@td_e2e_test(
    "TEST-TD-T2-PURE-006", 2, ["TD-F73"], "static",
    "All 8 preserved OpenBot 3-zone pub const contracts and ContextInspector live reachability remain unbroken.",
)
def test_t2_pure_006_preserved_openbot_pub_consts_static(ctx: RunContext) -> None:
    res = check_preserved_pub_consts(ctx.repo_root)
    assert res["all_preserved"] is True and res["context_inspector_live"] is True
    assert len(res["symbols"]) == 8


@td_e2e_test(
    "TEST-TD-T2-PURE-007", 2, ["TD-F73"], "static",
    "Exact 74 OpenBot plush assets (73 .webp + 1 .webm), 23 Apple Creations/Catalog routes, and lean Cargo.toml profiles remain intact.",
)
def test_t2_pure_007_plush_assets_apple_routes_and_lean_cargo_static(ctx: RunContext) -> None:
    plush = check_openbot_plush_assets(ctx.repo_root)
    routes = check_apple_creations_routes(ctx.repo_root)
    cargo = check_cargo_lean_profiles(ctx.repo_root)
    assert plush["webp_count"] == 73 and plush["webm_count"] == 1
    assert routes["handler_bindings"] >= 23 and cargo["extra_target_dirs"] == 0


@td_e2e_test(
    "TEST-TD-T2-PURE-008", 2, ["TD-F73"], "live",
    "Apple ContentHub / Cloud Creations zero-leak guard: draft and pending_review creations NEVER appear in /catalog/* or Bot recommendContent.",
)
def test_t2_pure_008_apple_creations_draft_zero_leak_live(ctx: RunContext) -> None:
    creator = ctx.register_user("t2p08c")
    bot = ctx.create_bot(creator, "leakchk")
    secret_title = f"UnpublishedSecret_{ctx.unique_tag('drf')}"
    created = ctx.http.post(
        "/api/v1/creations",
        bearer_token=creator.token,
        json_body={
            "kind": "book",
            "title": secret_title,
            "summary": "Unpublished draft summary",
            "author_display_name": creator.first_name,
            "visibility": "private",
            "payload": {"kind": "book", "author": creator.first_name, "chapters": [{"title": "Draft", "markdown": "Private"}]},
        },
    ).assert_status(200, 201).json()
    assert created.get("review_status") == "draft"
    cat = ctx.http.get("/api/v1/catalog/books", bearer_token=creator.token, query={"q": secret_title}).assert_status(200).json()
    rec = ctx.http.bot_api(bot.bot_token, "recommendContent", {"query": secret_title, "kind": "book"}).assert_status(200).json()
    iq = ctx.http.get("/api/v1/bots/inline-query", bearer_token=creator.token, query={"bot_username": bot.username, "query": secret_title}).assert_status(200).json()
    assert secret_title not in str(cat.get("items", []))
    assert secret_title not in str(rec.get("result", []))
    assert secret_title not in str(iq.get("results", []))


@td_e2e_test(
    "TEST-TD-T2-PURE-009", 2, ["TD-F73"], "static",
    "TEST_INFRA.md 3-prefix SHA-256 bit-for-bit integrity + TEST_READY.md prefix + read-only verify_ledger_closure Gates 1-6.6.",
)
def test_t2_pure_009_doc_prefixes_and_ledger_closure_static(ctx: RunContext) -> None:
    docs = check_doc_prefixes(ctx.repo_root, require_s13=True, require_test_ready_marker=False)
    ledger = run_ledger_closure_readonly(ctx.repo_root, strict_dist=False)
    assert docs["test_infra_s13_present"] is True and docs["test_ready_bytes"] >= 43891
    assert ledger["passed"] is True and ledger["non_dist_violations"] == 0
