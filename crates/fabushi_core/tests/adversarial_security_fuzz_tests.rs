//! Adversarial Security & Fuzzing Verification Harness for `fabushi_core::core::deep_links`
//! Covers deep links URL parser under fuzz vectors (malicious queries, shell metacharacters,
//! unknown schemes, path traversal).

use fabushi_core::core::deep_links::{DeepLinkResult, DeepLinksRouterDeepLinks};

// ============================================================================
// 1. Deep Links URL Parser Adversarial Fuzzing
// ============================================================================

#[test]
fn test_deep_links_fuzzing_malicious_queries_and_shell_metacharacters() {
    let router = DeepLinksRouterDeepLinks::default();

    // Adversarial vector list: shell injection, metacharacters, null bytes, bidirectional overrides, huge queries
    let vectors = [
        // Shell commands & injections
        "tg://resolve?domain=$(reboot)&post=1;whoami;",
        "tg://resolve?domain=test`cat /etc/passwd`&post=1",
        "tg://resolve?domain=test|nc -l 1337&post=1",
        "tg://resolve?domain=test&&rm -rf /&post=1",
        "tg://resolve?domain=test\n/bin/sh -c 'echo hacked'",
        "tg://resolve?domain=test\r\nevil=1",
        // Null bytes & control characters
        "tg://resolve?domain=user\0hidden&post=1",
        "tg://resolve?domain=\u{202E}gnp.elif\u{202D}&post=1", // RTL override
        // URL percent encoding malformations
        "tg://resolve?domain=foo%&post=1",
        "tg://resolve?domain=foo%%&post=1",
        "tg://resolve?domain=foo%ZZ&post=1",
        "tg://resolve?domain=foo%0&post=1",
        "tg://resolve?domain=foo%00bar&post=1",
        "tg://resolve?domain=hello+world%20test",
        // Edge delimiters
        "tg://resolve?&&&&&",
        "tg://resolve?key=",
        "tg://resolve?=value",
        "tg://resolve?===&&&===",
        // Missing or weird paths
        "tg://",
        "tg:///",
        "tg:////",
        "tg:resolve",
        "   ",
        "",
    ];

    for &vec in &vectors {
        // Must parse safely without panicking
        let ctx = DeepLinksRouterDeepLinks::parse_command(vec, true);

        // Dispatch must never crash
        let (result, _) = router.dispatch(&ctx);
        // None of these match the default router's internal registered commands
        assert!(matches!(
            result,
            DeepLinkResult::NotFound | DeepLinkResult::Unsupported
        ));
    }

    // Fuzz with large query payload (64 KB)
    let huge_domain = "A".repeat(65536);
    let huge_url = format!("tg://resolve?domain={}&param=1", huge_domain);
    let ctx_huge = DeepLinksRouterDeepLinks::parse_command(&huge_url, true);
    assert_eq!(ctx_huge.section, "resolve");
    assert_eq!(ctx_huge.param("domain").unwrap().len(), 65536);

    // Fuzz with 1,000 distinct query keys
    let mut multi_param_url = "tg://resolve?".to_string();
    for i in 0..1000 {
        if i > 0 {
            multi_param_url.push('&');
        }
        multi_param_url.push_str(&format!("k_{}={}", i, i * 2));
    }
    let ctx_multi = DeepLinksRouterDeepLinks::parse_command(&multi_param_url, true);
    assert_eq!(ctx_multi.params.len(), 1000);
    assert_eq!(ctx_multi.param("k_500"), Some("1000"));
}

#[test]
fn test_deep_links_unknown_schemes_and_path_traversal() {
    let router = DeepLinksRouterDeepLinks::default();

    // Unknown schemes must not be handled
    let unknown_schemes = [
        "http://telegram.org/resolve?domain=telegram",
        "https://t.me/telegram",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==",
        "smb://192.168.1.1/share",
        "ftp://malicious.org/script.sh",
    ];

    for &scheme in &unknown_schemes {
        assert!(!router.try_handle(scheme, true));
        let ctx = DeepLinksRouterDeepLinks::parse_command(scheme, true);
        let (res, _) = router.dispatch(&ctx);
        assert_eq!(res, DeepLinkResult::NotFound);
    }

    // Path traversal in tg:// URLs
    let traversals = [
        "tg://../../../../etc/passwd",
        "tg://settings/../../../../etc/shadow",
        "tg://chats/../settings/privacy",
        "tg://%2e%2e%2f%2e%2e%2f",
        "tg://..\\..\\windows\\system32",
    ];

    for &trav in &traversals {
        let ctx = DeepLinksRouterDeepLinks::parse_command(trav, true);
        let (res, _) = router.dispatch(&ctx);
        assert!(
            matches!(res, DeepLinkResult::NotFound | DeepLinkResult::Unsupported),
            "Traversal {} unexpectedly matched",
            trav
        );
    }

    // Test genuine routes and auth gating
    // 1. Auth required, no active session
    let (res_no_auth, skip1) = router.dispatch(&DeepLinksRouterDeepLinks::parse_command(
        "tg://chats/search",
        false,
    ));
    assert_eq!(res_no_auth, DeepLinkResult::NeedsAuth);
    assert!(skip1); // chats/search has skip_activation: true

    // 2. Auth required, active session present
    let (res_auth, skip2) =
        router.dispatch(&DeepLinksRouterDeepLinks::parse_command("tg://chats/search", true));
    assert_eq!(res_auth, DeepLinkResult::Handled);
    assert!(skip2);

    // 3. Settings route
    let (res_settings, _) = router.dispatch(&DeepLinksRouterDeepLinks::parse_command(
        "tg://settings/privacy",
        true,
    ));
    assert_eq!(res_settings, DeepLinkResult::Handled);
}

