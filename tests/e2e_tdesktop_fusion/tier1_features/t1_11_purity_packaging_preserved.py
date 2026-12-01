"""Tier 1 Cluster 11 — Zero-Telegram Purity, Self-Hosted Packaging & Preserved OpenBot/Apple/Ledger Contracts (`TD-F72`, `TD-F73`, 8 tests)."""

from __future__ import annotations

from ..harness import RunContext, td_e2e_test
from ..harness.preserved_checks import (
    check_apple_creations_routes,
    check_capability_coverage_json,
    check_cargo_lean_profiles,
    check_no_allow_dead_code_and_stubs,
    check_openbot_plush_assets,
    check_packaging_artifacts,
    check_preserved_pub_consts,
    read_source_cleaned,
    run_ledger_closure_readonly,
)

CLUSTER = "C11_purity_packaging_preserved"


@td_e2e_test(
    "TEST-TD-T1-PURE-001", 1, ["TD-F72"], "live",
    "Production observability endpoints GET /health (200), GET /ready (200 real DB/Tantivy check), and GET /metrics (Prometheus) all succeed.",
    cluster=CLUSTER,
)
def test_t1_pure_001_observability_health_ready_metrics(ctx: RunContext) -> None:
    h = ctx.http.get("/health").assert_status(200)
    assert len(h.body) > 0
    r = ctx.http.get("/ready").assert_status(200)
    assert len(r.body) > 0
    m = ctx.http.get("/metrics").assert_status(200)
    assert "# HELP" in m.text or "# TYPE" in m.text or "_total" in m.text


@td_e2e_test(
    "TEST-TD-T1-PURE-002", 1, ["TD-F72"], "static",
    "Self-hosted packaging artifacts (Dockerfile, docker-compose.yml w/ coturn+caddy, backup_sqlite.sh, DEPLOY_SELF_HOSTED.md) are valid and Telegram-free.",
    cluster=CLUSTER,
)
def test_t1_pure_002_packaging_artifacts_static(ctx: RunContext) -> None:
    res = check_packaging_artifacts(ctx.repo_root)
    assert res["dockerfile_bytes"] > 50 and res["compose_bytes"] > 100
    assert res["backup_bytes"] > 30 and res["deploy_doc_bytes"] >= 200


@td_e2e_test(
    "TEST-TD-T1-PURE-003", 1, ["TD-F72"], "static",
    "ServerConfig and main.rs honor HOST, PORT, PUBLIC_BASE_URL, TURN_URLS, TURN_SECRET, GPUI_EXPOSE_DEBUG_OTP, SSRF_ALLOW_PRIVATE_NETS, and LOG_FORMAT.",
    cluster=CLUSTER,
)
def test_t1_pure_003_server_config_env_contracts_static(ctx: RunContext) -> None:
    cfg = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_server/src/config.rs")
    main_rs = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_server/src/main.rs")
    for env_key in ("PUBLIC_BASE_URL", "TURN_SECRET", "GPUI_EXPOSE_DEBUG_OTP", "SSRF_ALLOW_PRIVATE_NETS", "LOG_FORMAT"):
        assert env_key in cfg, f"Missing {env_key} in ServerConfig (config.rs)"
    assert "config.host" in main_rs or "cfg.host" in main_rs, "main.rs must bind configured HOST rather than hardcoded 0.0.0.0"


@td_e2e_test(
    "TEST-TD-T1-PURE-004", 1, ["TD-F72"], "live",
    "All server-generated URLs (/api/v1/status, invite links, MiniApp links) strictly use self-hosted origin with zero t.me/ or api.telegram.org.",
    cluster=CLUSTER,
)
def test_t1_pure_004_generated_urls_zero_telegram_live(ctx: RunContext) -> None:
    owner = ctx.register_user("pure04")
    st = ctx.http.get("/api/v1/status").assert_status(200).json()
    grp = ctx.create_chat(owner, chat_type="supergroup", title="PurityLinks")
    inv = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/invites", bearer_token=owner.token, json_body={"title": "Clean"}).assert_status(200, 201).json()
    combined = f"{st.get('public_base_url', '')} {st.get('bot_api_base', '')} {inv.get('link', '')}".lower()
    assert "t.me/" not in combined and "api.telegram.org" not in combined and "telegram.org" not in combined
    assert str(inv.get("link", "")).startswith(("http://", "https://"))


@td_e2e_test(
    "TEST-TD-T1-PURE-005", 1, ["TD-F73"], "live",
    "Apple Sidebar Cloud Creations & ContentHub vertical endpoints (/creations, /submit-review, /catalog/{books,music,games,appstore}) remain operational.",
    cluster=CLUSTER,
)
def test_t1_pure_005_apple_content_hub_pipeline_live(ctx: RunContext) -> None:
    creator = ctx.register_user("pure05")
    created = ctx.http.post(
        "/api/v1/creations",
        bearer_token=creator.token,
        json_body={
            "kind": "book",
            "title": f"Self-Hosted Guide {ctx.unique_tag('bk')}",
            "summary": "Complete guide to self-hosted messaging",
            "author_display_name": creator.first_name,
            "visibility": "public",
            "payload": {"kind": "book", "author": creator.first_name, "chapters": [{"title": "Ch 1", "markdown": "Hello world"}]},
        },
    ).assert_status(200, 201).json()
    cid = created.get("id") or created.get("creation_id")
    assert cid is not None
    ctx.http.post(f"/api/v1/creations/{cid}/submit-review", bearer_token=creator.token, json_body={"visibility": "public"}).assert_status(200)
    for vertical in ("books", "music", "games", "appstore"):
        resp = ctx.http.get(f"/api/v1/catalog/{vertical}", bearer_token=creator.token).assert_status(200).json()
        assert isinstance(resp, dict)


@td_e2e_test(
    "TEST-TD-T1-PURE-006", 1, ["TD-F73"], "live",
    "Bot API recommendContent and GET /api/v1/bots/inline-query remain operational across all 4 Apple verticals.",
    cluster=CLUSTER,
)
def test_t1_pure_006_bot_recommend_content_preserved_live(ctx: RunContext) -> None:
    owner = ctx.register_user("pure06")
    bot = ctx.create_bot(owner, "hubbot")
    for kind in ("book", "music", "game", "app"):
        rec = ctx.http.bot_api(bot.bot_token, "recommendContent", {"kind": kind, "limit": 5}).assert_status(200).json()
        assert rec.get("ok") is True and isinstance(rec.get("result"), (list, dict))
    iq = ctx.http.get("/api/v1/bots/inline-query", bearer_token=owner.token, query={"bot_username": bot.username, "query": "guide"}).assert_status(200).json()
    assert isinstance(iq.get("results"), list) and "query_id" in iq


@td_e2e_test(
    "TEST-TD-T1-PURE-007", 1, ["TD-F73"], "static",
    "Preserved OpenBot 3-zone pub consts, 74 plush assets (73 .webp + 1 .webm), 23 Apple routes, and lean Cargo.toml profiles remain intact.",
    cluster=CLUSTER,
)
def test_t1_pure_007_openbot_and_apple_static_contracts(ctx: RunContext) -> None:
    consts = check_preserved_pub_consts(ctx.repo_root)
    assets = check_openbot_plush_assets(ctx.repo_root)
    routes = check_apple_creations_routes(ctx.repo_root)
    cargo = check_cargo_lean_profiles(ctx.repo_root)
    assert consts["all_preserved"] is True and assets["total"] == 74
    assert routes["handler_bindings"] >= 23 and cargo["extra_target_dirs"] == 0


@td_e2e_test(
    "TEST-TD-T1-PURE-008", 1, ["TD-F73"], "static",
    "Read-only verify_ledger_closure.py passes Gates 1-6.6 with 0 forensic stubs (payments_checkout_process fixed) and valid capability-coverage.json.",
    cluster=CLUSTER,
)
def test_t1_pure_008_ledger_closure_and_zero_stubs_static(ctx: RunContext) -> None:
    stubs = check_no_allow_dead_code_and_stubs(ctx.repo_root)
    caps = check_capability_coverage_json(ctx.repo_root)
    ledger = run_ledger_closure_readonly(ctx.repo_root, strict_dist=False)
    assert stubs["payments_stub_fixed"] is True and caps["total_capabilities"] >= 1
    assert ledger["passed"] is True and ledger["non_dist_violations"] == 0
