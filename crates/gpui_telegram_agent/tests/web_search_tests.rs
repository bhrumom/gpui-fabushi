use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use fabushi_harness::web_search::{
    CascadeEngine, WebSearchHit, WebSearchProvider, build_cascade_plan, decode_bing_tracking_url,
    decode_html_entities, decode_response_bytes, is_plain_text_content_type,
    normalize_wikimedia_queries, parse_bing_html, parse_duckduckgo_html, parse_duckduckgo_lite,
    parse_wikimedia_search_json, unwrap_ddg_redirect, verify_results_match_query,
};
use gpui_telegram_agent::hermes::tools_web_media::{
    ExtractedWebPage, WebSearchResult, html_to_markdown,
};
use gpui_telegram_agent::hermes::toolsets::{
    HermesToolContext, HermesToolExecutor, LockedToolPolicy, ToolsetPreset, ToolsetRegistry,
    all_builtin_tool_specs,
};
use serde_json::json;
use tempfile::TempDir;

#[test]
fn test_parse_duckduckgo_html_unwraps_uddg_and_filters_ads() {
    let html = r#"
    <div class="results">
      <div class="result">
        <a class="result__a" href="https://duckduckgo.com/y.js?ad_provider=bing">Sponsored Ad</a>
        <a class="result__snippet">Buy something</a>
      </div>
      <div class="result">
        <h2 class="result__title">
          <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.fodizi.net%2Ffojing%2Fother%2F2653.html&amp;rut=abc123"><b>僧伽吒经</b> - 佛经经文 - 佛弟子文库</a>
        </h2>
        <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.fodizi.net%2Ffojing%2Fother%2F2653.html">
          <b>僧伽吒经</b>卷第一 如是我闻&mdash;一时，婆伽婆在王舍城灵鹫山中。
        </a>
      </div>
      <div class="result">
        <a class="result__a" href="https://zh.wikisource.org/zh-hans/%E5%83%A7%E4%BC%BD%E5%90%92%E7%B6%93">僧伽吒经 - 维基文库</a>
        <div class="result__snippet">本作品收录于《大正新修大藏经》&hellip;</div>
      </div>
      <div class="result">
        <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.fodizi.net%2Ffojing%2Fother%2F2653.html">Duplicate Link</a>
        <div class="result__snippet">Duplicate should be deduped.</div>
      </div>
    </div>
    "#;

    let hits = parse_duckduckgo_html(html, 5);
    assert_eq!(hits.len(), 2, "ad and duplicate URL must be filtered out");
    assert_eq!(hits[0].title, "僧伽吒经 - 佛经经文 - 佛弟子文库");
    assert_eq!(hits[0].url, "https://www.fodizi.net/fojing/other/2653.html");
    assert!(hits[0].snippet.contains("如是我闻—一时"));
    assert_eq!(hits[0].source, "duckduckgo");

    assert_eq!(hits[1].title, "僧伽吒经 - 维基文库");
    assert_eq!(
        hits[1].url,
        "https://zh.wikisource.org/zh-hans/%E5%83%A7%E4%BC%BD%E5%90%92%E7%B6%93"
    );
    assert!(hits[1].snippet.contains("大藏经》…"));
}

#[test]
fn test_parse_duckduckgo_lite_handles_single_quotes_and_href_before_class() {
    let html = r#"
    <table>
      <tr>
        <td><a rel="nofollow" href="https://www.gushiwen.cn/guwen/book.aspx?id=333" class='result-link'>僧伽吒经全文_古文岛</a></td>
      </tr>
      <tr>
        <td class='result-snippet'>僧伽吒法门是一切正法之聚，共四卷。</td>
      </tr>
      <tr>
        <td><a rel="nofollow" href="https://www.xiangfo.net/info/info.aspx?id=I100120&amp;typeno=1" class='result-link'>僧伽吒经（全文完整版）</a></td>
      </tr>
      <tr>
        <td class="result-snippet">卷第一 如是我闻：一时，婆伽婆在王舍城灵鹫山中。</td>
      </tr>
    </table>
    "#;

    let hits = parse_duckduckgo_lite(html, 5);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].url, "https://www.gushiwen.cn/guwen/book.aspx?id=333");
    assert_eq!(hits[0].title, "僧伽吒经全文_古文岛");
    assert!(hits[0].snippet.contains("僧伽吒法门"));
    assert_eq!(hits[0].source, "duckduckgo_lite");
    assert_eq!(
        hits[1].url,
        "https://www.xiangfo.net/info/info.aspx?id=I100120&typeno=1"
    );
    assert!(hits[1].snippet.contains("王舍城灵鹫山中"));
}

#[test]
fn test_parse_bing_html_decodes_tracking_url_and_anti_decoy_guard() {
    let bing_tracking_html = r#"
    <ol id="b_results">
      <li class="b_algo">
        <h2><a href="https://www.bing.com/ck/a?!&amp;&amp;p=xyz&amp;u=a1aHR0cHM6Ly93d3cuZm9kaXppLm5ldC9mb2ppbmcvb3RoZXIvMjY1My5odG1s&amp;ntb=1">僧伽吒经全文 - 佛弟子文库</a></h2>
        <div class="b_caption"><p>僧伽吒经卷第一 如是我闻：一时，婆伽婆在王舍城灵鹫山中。</p></div>
      </li>
      <li class="b_algo">
        <h2><a href="https://zh.wikisource.org/zh-hans/%E5%83%A7%E4%BC%BD%E5%90%92%E7%B6%93">僧伽吒經 - 維基文庫</a></h2>
        <div class="b_caption"><p>北魏月婆首那譯，僧伽吒經共四卷。</p></div>
      </li>
    </ol>
    "#;

    let hits = parse_bing_html(bing_tracking_html, 5);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].url, "https://www.fodizi.net/fojing/other/2653.html");
    assert!(verify_results_match_query("僧伽吒经 全文", &hits));
    assert!(verify_results_match_query(
        "僧伽吒经 全文 完整版 site:baike.baidu.com OR site:goodweb.cn OR 佛教经典",
        &hits
    ));

    // Direct URL decoder unit assertion.
    assert_eq!(
        decode_bing_tracking_url(
            "https://www.bing.com/ck/a?!&&p=123&u=a1aHR0cHM6Ly93d3cuZm9kaXppLm5ldC9mb2ppbmcvb3RoZXIvMjY1My5odG1s&ntb=1"
        ),
        "https://www.fodizi.net/fojing/other/2653.html"
    );
    assert_eq!(
        unwrap_ddg_redirect("//duckduckgo.com/l/?uddg=https%3A%2F%2Ftokio.rs%2F&rut=1"),
        "https://tokio.rs/"
    );

    // Silent Bing datacenter decoy results MUST be rejected by anti-decoy relevance guard.
    let decoy_hits = vec![
        WebSearchHit {
            title: "海底捞_百度百科".into(),
            url: "https://baike.baidu.com/item/haidilao".into(),
            snippet: "海底捞火锅品牌介绍".into(),
            source: "bing".into(),
        },
        WebSearchHit {
            title: "壶关县人民政府门户网站".into(),
            url: "http://www.huguan.gov.cn/".into(),
            snippet: "壶关县2024年国民经济和社会发展统计公报".into(),
            source: "bing".into(),
        },
        WebSearchHit {
            title: "Download the EA app".into(),
            url: "https://www.ea.com/ea-app".into(),
            snippet: "Powering next generation of PC gaming".into(),
            source: "bing".into(),
        },
    ];
    assert!(
        !verify_results_match_query("僧伽吒经 全文", &decoy_hits),
        "unrelated Bing decoy hits must be rejected"
    );
    assert!(
        !verify_results_match_query(
            "僧伽吒经 全文 完整版 site:baike.baidu.com OR site:goodweb.cn OR 佛教经典",
            &decoy_hits
        ),
        "unrelated Bing decoy hits must be rejected for operator queries too"
    );

    // Genuine English results must pass.
    let en_hits = vec![
        WebSearchHit {
            title: "Tokio - An asynchronous Rust runtime".into(),
            url: "https://tokio.rs/".into(),
            snippet: "Tokio is a runtime for writing reliable async Rust applications.".into(),
            source: "bing".into(),
        },
        WebSearchHit {
            title: "tokio - Rust - Docs.rs".into(),
            url: "https://docs.rs/tokio/latest/tokio/".into(),
            snippet: "Event-driven async runtime for Rust.".into(),
            source: "bing".into(),
        },
    ];
    assert!(verify_results_match_query("rust tokio async", &en_hits));
}

#[test]
fn test_wikimedia_query_normalization_and_json_parser() {
    let candidates = normalize_wikimedia_queries(
        "僧伽吒经 全文 完整版 site:baike.baidu.com OR site:goodweb.cn OR 佛教经典",
    );
    assert_eq!(candidates.first().map(String::as_str), Some("僧伽吒经"));

    let simple_candidates = normalize_wikimedia_queries("《僧伽吒经》 完整全文 节选");
    assert_eq!(
        simple_candidates.first().map(String::as_str),
        Some("僧伽吒经")
    );

    let mediawiki_json = json!({
        "query": {
            "search": [
                {
                    "title": "僧伽吒經/卷01",
                    "pageid": 878436,
                    "snippet": "<span class=\"searchmatch\">僧伽吒</span>經卷第一 &quot;如是我聞&quot;"
                }
            ]
        }
    });
    let hits = parse_wikimedia_search_json(
        &mediawiki_json,
        "wikisource_zh",
        "https://zh.wikisource.org/zh-hans/",
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "僧伽吒經/卷01");
    assert!(hits[0].url.starts_with("https://zh.wikisource.org/zh-hans/"));
    assert!(hits[0].url.contains('/'));
    assert!(!hits[0].snippet.contains("<span"));
    assert!(hits[0].snippet.contains("僧伽吒"));
    assert!(hits[0].snippet.contains("\"如是我聞\""));
}

#[test]
fn test_gb2312_gb18030_charset_decoding_and_numeric_html_entities() {
    // Authentic GB18030 bytes for: "僧伽吒经卷第一 如是我闻：一时，婆伽婆在王舍城灵鹫山中。"
    let gb18030_sutra: &[u8] = &[
        0xC9, 0xAE, 0xD9, 0xA4, 0xDF, 0xB8, 0xBE, 0xAD, 0xBE, 0xED, 0xB5, 0xDA, 0xD2, 0xBB, 0x20,
        0xC8, 0xE7, 0xCA, 0xC7, 0xCE, 0xD2, 0xCE, 0xC5, 0xA3, 0xBA, 0xD2, 0xBB, 0xCA, 0xB1, 0xA3,
        0xAC, 0xC6, 0xC5, 0xD9, 0xA4, 0xC6, 0xC5, 0xD4, 0xDA, 0xCD, 0xF5, 0xC9, 0xE1, 0xB3, 0xC7,
        0xC1, 0xE9, 0xF0, 0xD5, 0xC9, 0xBD, 0xD6, 0xD0, 0xA1, 0xA3,
    ];
    let expected = "僧伽吒经卷第一 如是我闻：一时，婆伽婆在王舍城灵鹫山中。";

    // Case 1: fodizi.net style — Content-Type omits charset, HTML declares <meta charset="gb2312">.
    let mut html_meta = Vec::new();
    html_meta.extend_from_slice(b"<!DOCTYPE html><html><head><meta charset=\"gb2312\"><title>");
    html_meta.extend_from_slice(&gb18030_sutra[..8]);
    html_meta.extend_from_slice(b"</title></head><body><p>");
    html_meta.extend_from_slice(gb18030_sutra);
    html_meta.extend_from_slice(b"</p></body></html>");

    let decoded_meta = decode_response_bytes(&html_meta, Some("text/html"));
    assert!(decoded_meta.contains(expected), "decoded={decoded_meta}");
    assert!(!decoded_meta.contains('\u{FFFD}'));

    // Case 2: HTTP Content-Type header declares charset=gbk.
    let decoded_header = decode_response_bytes(gb18030_sutra, Some("text/plain; charset=gbk"));
    assert_eq!(decoded_header, expected);
    assert!(is_plain_text_content_type(Some("text/plain; charset=gbk")));
    assert!(!is_plain_text_content_type(Some("text/html; charset=utf-8")));

    // Case 3: Undeclared raw GB18030 bytes (neither header nor <meta>).
    let decoded_heuristic = decode_response_bytes(gb18030_sutra, None);
    assert_eq!(decoded_heuristic, expected);

    // Case 4: UTF-8 BOM stripped cleanly.
    let mut bom_utf8 = vec![0xEF, 0xBB, 0xBF];
    bom_utf8.extend_from_slice("僧伽吒经".as_bytes());
    assert_eq!(decode_response_bytes(&bom_utf8, None), "僧伽吒经");

    // Case 5: Numeric decimal, numeric hex, and named HTML entities + html_to_markdown delegation.
    let decoded_entities = decode_html_entities(
        "&#20711;&#20285;&#x5412;&#X7ECF; &mdash; &ldquo;如是我闻&rdquo; &hellip; &middot;",
    );
    assert_eq!(decoded_entities, "僧伽吒经 — “如是我闻” … ·");

    let page: ExtractedWebPage = html_to_markdown(
        "<html><head><title>&#20711;&#20285;&#21522;&#32463;</title><script>evil()</script></head>\
         <body><!-- hidden comment --><h1>&#x50E7;伽吒经</h1><p>正文&nbsp;<a href=\"https://example.com/1?a=1&amp;b=2\">卷一</a></p></body></html>",
        true,
    );
    assert_eq!(page.title, "僧伽吒经");
    assert!(page.markdown.contains("# 僧伽吒经"));
    assert!(page.markdown.contains("[卷一](https://example.com/1?a=1&b=2)"));
    assert!(!page.markdown.contains("hidden comment"));
    assert!(!page.markdown.contains("evil()"));
    assert_eq!(page.links.len(), 1);
}

#[test]
fn test_cascade_plan_graceful_missing_key_fallback_and_ssrf_blocking() {
    let empty_env = |_k: &str| -> Option<String> { None };

    // Default Auto cascades through all 5 keyless engines without requiring API keys.
    let auto_plan = build_cascade_plan(WebSearchProvider::Auto, None, &empty_env).expect("auto");
    assert_eq!(auto_plan.fallback_reason, None);
    assert_eq!(
        auto_plan.engines,
        vec![
            CascadeEngine::DuckDuckGoHtml,
            CascadeEngine::DuckDuckGoLite,
            CascadeEngine::BingHtml,
            CascadeEngine::Wikimedia,
            CascadeEngine::DuckDuckGoInstant,
        ]
    );

    // Explicit tavily/brave/perplexity/searxng without env vars MUST gracefully fall back.
    for (prov, expected_var) in [
        (WebSearchProvider::Tavily, "TAVILY_API_KEY"),
        (WebSearchProvider::Brave, "BRAVE_API_KEY"),
        (WebSearchProvider::Perplexity, "PERPLEXITY_API_KEY"),
        (WebSearchProvider::Searxng, "SEARXNG_URL"),
    ] {
        let plan = build_cascade_plan(prov, None, &empty_env)
            .expect("missing API key must fall back instead of hard failing");
        let reason = plan
            .fallback_reason
            .as_deref()
            .expect("fallback_reason must explain skipped provider");
        assert!(
            reason.contains(expected_var),
            "fallback reason '{reason}' should mention {expected_var}"
        );
        assert_eq!(plan.engines[0], CascadeEngine::DuckDuckGoHtml);
        assert!(plan.engines.contains(&CascadeEngine::Wikimedia));
    }

    // FABUSHI_TAVILY_API_KEY takes priority over TAVILY_API_KEY and precedes keyless fallback.
    let mut env_map = HashMap::new();
    env_map.insert("TAVILY_API_KEY", "std-key");
    env_map.insert("FABUSHI_TAVILY_API_KEY", "brand-key");
    let custom_env = |k: &str| env_map.get(k).map(|s| (*s).to_string());
    let plan = build_cascade_plan(WebSearchProvider::Auto, None, &custom_env).expect("auto+key");
    assert_eq!(
        plan.engines[0],
        CascadeEngine::Tavily("brand-key".to_string())
    );
    assert_eq!(plan.engines[1], CascadeEngine::DuckDuckGoHtml);

    // Explicit endpoint_override pins strictly to 1 engine (no cross-host leakage).
    let pinned = build_cascade_plan(
        WebSearchProvider::DuckDuckGo,
        Some("https://example.com/search"),
        &empty_env,
    )
    .expect("public endpoint");
    assert_eq!(pinned.engines, vec![CascadeEngine::DuckDuckGoHtml]);

    // Unsafe SSRF endpoint_override URLs are strictly blocked.
    for unsafe_url in [
        "http://127.0.0.1:8080/search",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.5/internal",
        "http://0x7f000001/search",
        "http://[::1]:3000/search",
        "file:///etc/passwd",
    ] {
        let err = build_cascade_plan(WebSearchProvider::Auto, Some(unsafe_url), &empty_env)
            .expect_err(&format!("SSRF URL must be blocked: {unsafe_url}"));
        assert!(
            err.contains("Blocked unsafe endpoint_url"),
            "unexpected error for {unsafe_url}: {err}"
        );
    }
}

#[tokio::test]
async fn test_executor_web_search_schema_ssrf_and_web_fetch_alias() {
    // 1. Verify schema exposes 'auto' and zero-config engines.
    let specs = all_builtin_tool_specs();
    let ws_spec = specs
        .iter()
        .find(|s| s.name == "web_search")
        .expect("web_search spec");
    let enum_vals: Vec<&str> = ws_spec.parameters_schema["properties"]["provider"]["enum"]
        .as_array()
        .expect("provider enum")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for expected in [
        "auto",
        "duckduckgo",
        "bing",
        "wikimedia",
        "searxng",
        "tavily",
        "perplexity",
        "brave",
    ] {
        assert!(
            enum_vals.contains(&expected),
            "web_search provider enum missing '{expected}'"
        );
    }

    // Preserve WebSearchResult struct compatibility.
    let sample = WebSearchResult {
        title: "僧伽吒经".into(),
        url: "https://example.com".into(),
        snippet: "如是我闻".into(),
        source: "duckduckgo".into(),
    };
    assert_eq!(sample.title, "僧伽吒经");

    let dir = TempDir::new().expect("tempdir");
    let ctx = HermesToolContext::new(dir.path())
        .with_session("sess_web_test", 1)
        .with_preset(ToolsetPreset::HermesTelegram);

    // 2. Missing query & unsupported provider return clean errors without network I/O.
    let missing_q = HermesToolExecutor::execute("web_search", json!({}), &ctx).await;
    assert!(!missing_q.success);
    assert!(missing_q.output.contains("Missing required 'query'"));

    let bad_prov = HermesToolExecutor::execute(
        "web_search",
        json!({ "query": "test", "provider": "nonexistent_engine" }),
        &ctx,
    )
    .await;
    assert!(!bad_prov.success);
    assert!(bad_prov.output.contains("Unsupported web_search provider"));

    // 3. SSRF endpoint_url blocked on web_search.
    let ssrf_search = HermesToolExecutor::execute(
        "web_search",
        json!({ "query": "test", "endpoint_url": "http://127.0.0.1:9999/search" }),
        &ctx,
    )
    .await;
    assert!(!ssrf_search.success);
    assert!(ssrf_search.output.contains("Blocked unsafe endpoint_url"));

    // 4. `web_fetch` and `webfetch` aliases route cleanly to `web_extract` (SSRF check proves dispatch).
    for alias in ["web_fetch", "webfetch"] {
        let res = HermesToolExecutor::execute(
            alias,
            json!({ "url": "http://169.254.169.254/latest/meta-data/" }),
            &ctx,
        )
        .await;
        assert!(!res.success);
        assert_eq!(
            res.tool_name, "web_extract",
            "alias '{alias}' must dispatch to web_extract"
        );
        assert!(
            !res.output.contains("Unknown Hermes tool"),
            "alias '{alias}' must not fail as unknown tool: {}",
            res.output
        );
    }

    // 5. Immutable browser subagent LockedToolPolicy still blocks `web_fetch` alias!
    let mut locked_ctx = HermesToolContext::new(dir.path()).with_session("sess_locked", 1);
    locked_ctx.toolsets = Arc::new(RwLock::new(ToolsetRegistry::new_locked(
        LockedToolPolicy::for_browser_subagent(),
    )));
    let blocked = HermesToolExecutor::execute(
        "web_fetch",
        json!({ "url": "https://example.com" }),
        &locked_ctx,
    )
    .await;
    assert!(!blocked.success);
    assert!(
        blocked.output.contains("blocked by immutable subagent policy"),
        "browser subagent must still block web_fetch alias: {}",
        blocked.output
    );
}

#[test]
fn test_html5_header_preserves_body_and_bare_lt_terminates() {
    // Regression: `<header>` must never match `strip_tag_blocks(..., "head")` and wipe body.
    let html5 = r#"<!DOCTYPE html>
<html lang="zh-Hans">
<head><meta charset="utf-8"><title>僧伽吒经</title></head>
<body>
  <header id="head"><nav><a href="/">首页</a></nav></header>
  <main><h1>僧伽吒经卷第一</h1><p>如是我闻：一时，婆伽婆在王舍城灵鹫山中。</p></main>
</body>
</html>"#;
    let page = html_to_markdown(html5, true);
    assert_eq!(page.title, "僧伽吒经");
    assert!(
        page.markdown.contains("如是我闻：一时，婆伽婆在王舍城灵鹫山中"),
        "HTML5 <header> must not wipe page body: {}",
        page.markdown
    );

    // Regression: bare `<` without closing `>` must terminate cleanly (no infinite loop).
    let bare_lt = html_to_markdown("<p>a < b and c < d", false);
    assert!(bare_lt.markdown.contains("a < b and c < d"));
    let bare_lt_in_link = html_to_markdown("<a href=\"https://example.com\">x < y", true);
    assert!(bare_lt_in_link.title.is_empty());
}

#[test]
fn test_multibyte_cjk_gaps_do_not_panic_in_ddg_and_bing_parsers() {
    // >4KB CJK gap after a DDG anchor so `end_pos + 4096` lands inside a 3-byte UTF-8 char.
    let cjk_gap_5kb = "僧".repeat(1700); // 5,100 bytes
    let ddg_html = format!(
        r#"<a class="result__a" href="https://example.com/1">僧伽吒经</a><div>{cjk_gap_5kb}</div><a class="result__a" href="https://example.com/2">僧伽吒经卷二</a><div class="result__snippet">卷二正文</div>"#
    );
    let ddg_hits = parse_duckduckgo_html(&ddg_html, 5);
    assert_eq!(ddg_hits.len(), 2);
    assert_eq!(ddg_hits[1].snippet, "卷二正文");

    // >16KB CJK gap inside a Bing `b_algo` block so `start + 16_384` lands inside a 3-byte char.
    let cjk_gap_18kb = "经".repeat(6000); // 18,000 bytes
    let bing_html = format!(
        r#"<ol><li class="b_algo"><h2><abbr title="x">T</abbr><a href="https://example.com/sutra">僧伽吒经</a></h2><p>如是我闻</p><div>{cjk_gap_18kb}</div></li></ol>"#
    );
    let bing_hits = parse_bing_html(&bing_html, 5);
    assert_eq!(bing_hits.len(), 1);
    assert_eq!(bing_hits[0].url, "https://example.com/sutra");
    assert_eq!(bing_hits[0].snippet, "如是我闻");
}

