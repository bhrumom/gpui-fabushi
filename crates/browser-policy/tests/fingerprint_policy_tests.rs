//! Comprehensive unit & security-invariant tests for Layer 0 fingerprint templates,
//! deterministic seed derivation, cross-field anti-detect auditing, and SSRF proxy validation.

use browser_policy::{
    AuditGrade, AuditSeverity, CURATED_FINGERPRINT_TEMPLATES, CdpOverrideCommand, ExitGeoHint,
    FingerprintProfileSpec, FingerprintTemplateError, NoiseMode, OsFamily, ProxyProfileSpec,
    ProxyProtocol, ProxyValidationError, UserAgentBrandSpec, WebRtcPolicyMode,
    audit_fingerprint_profile, build_chromium_ua_brands, build_fingerprint_cdp_commands,
    build_fingerprint_stealth_js, derive_domain_seed, derive_seed_hex_from_bytes,
    derive_stable_media_device_id, derive_sub_seed_hex, deterministic_signed_noise,
    deterministic_unit_f64, find_template, instantiate_template, is_valid_noise_seed_hex,
    list_template_summaries, select_template_for_os, standard_font_families_for_os,
    validate_account_proxy_spec,
};

fn sample_seed() -> String {
    derive_seed_hex_from_bytes(b"fabushi-test-profile-seed-v1")
}

#[test]
fn curated_templates_cover_all_os_families_and_score_100_across_chromium_versions() {
    assert!(
        CURATED_FINGERPRINT_TEMPLATES.len() >= 10,
        "expected at least 10 curated templates"
    );
    assert_eq!(
        list_template_summaries().len(),
        CURATED_FINGERPRINT_TEMPLATES.len()
    );

    let seed = sample_seed();
    for major in [136u32, 142, 156] {
        for tpl in CURATED_FINGERPRINT_TEMPLATES {
            let profile = instantiate_template(tpl.id, "prof-1", tpl.display_name, major, &seed)
                .unwrap_or_else(|e| panic!("template {} failed: {e}", tpl.id));

            assert_eq!(profile.chromium_major, major);
            assert!(
                profile.user_agent.contains(&format!("{major}.0.0.0")),
                "template {} UA '{}' missing Chromium major {major}",
                tpl.id,
                profile.user_agent
            );
            assert!(
                profile
                    .client_hints
                    .brands
                    .iter()
                    .any(|b| b.brand == "Chromium" && b.version == major.to_string()),
                "template {} brands missing Chromium {major}",
                tpl.id
            );

            let report = audit_fingerprint_profile(&profile, major, None);
            assert_eq!(
                report.score, 100,
                "template {} should score 100, got {} with findings: {:?}",
                tpl.id, report.score, report.findings
            );
            assert_eq!(report.grade, AuditGrade::Excellent);
            assert!(report.is_clean());
            assert!(!report.has_blocking_issues());
        }
    }

    // Verify select_template_for_os returns matching OS family for all 5 OsFamily variants.
    for os in [
        OsFamily::MacOs,
        OsFamily::Windows,
        OsFamily::Linux,
        OsFamily::Android,
        OsFamily::Ios,
    ] {
        let selected = select_template_for_os(os, &seed);
        assert_eq!(selected.os_family, os);
        assert_eq!(find_template(selected.id), Some(selected));
    }
}

#[test]
fn instantiate_template_rejects_invalid_inputs_and_sync_chromium_major_realigns() {
    let seed = sample_seed();
    assert_eq!(
        instantiate_template("nonexistent", "p1", "Test", 156, &seed),
        Err(FingerprintTemplateError::UnknownTemplate("nonexistent".into()))
    );
    assert_eq!(
        instantiate_template("macos_15_m3_pro", "   ", "Test", 156, &seed),
        Err(FingerprintTemplateError::EmptyProfileId)
    );
    assert_eq!(
        instantiate_template("macos_15_m3_pro", "p1", "Test", 89, &seed),
        Err(FingerprintTemplateError::InvalidChromiumMajor(89))
    );
    assert_eq!(
        instantiate_template("macos_15_m3_pro", "p1", "Test", 156, "0".repeat(64)),
        Err(FingerprintTemplateError::InvalidNoiseSeed)
    );

    let mut profile =
        instantiate_template("win11_desktop_rtx4060", "p2", "Win11", 136, &seed).unwrap();
    // Launching Chromium 136 profile against Chromium 156 runtime triggers Critical mismatch.
    let drifted = audit_fingerprint_profile(&profile, 156, None);
    assert_eq!(drifted.grade, AuditGrade::Critical);
    assert!(drifted.findings.iter().any(|f| f.code == "FP_CHROMIUM_MAJOR_MISMATCH"));
    assert!(drifted.findings.iter().any(|f| f.code == "FP_UA_CHROME_VERSION_MISMATCH"));
    assert!(drifted.findings.iter().any(|f| f.code == "FP_CH_UA_BRAND_VERSION_MISMATCH"));

    // sync_chromium_major realigns UA + Sec-CH-UA + full_version_list cleanly.
    profile.sync_chromium_major(156);
    let synced = audit_fingerprint_profile(&profile, 156, None);
    assert_eq!(synced.score, 100);
    assert_eq!(synced.grade, AuditGrade::Excellent);
}

#[test]
fn deterministic_seeds_media_ids_and_noise_are_stable_and_isolated() {
    let seed_a = derive_seed_hex_from_bytes(b"account-alpha");
    let seed_b = derive_seed_hex_from_bytes(b"account-beta");
    assert!(is_valid_noise_seed_hex(&seed_a));
    assert!(is_valid_noise_seed_hex(&seed_b));
    assert_ne!(seed_a, seed_b);

    // Reject bad seeds.
    assert!(!is_valid_noise_seed_hex(""));
    assert!(!is_valid_noise_seed_hex(&"0".repeat(64)));
    assert!(!is_valid_noise_seed_hex(&"a".repeat(63)));
    assert!(!is_valid_noise_seed_hex(&format!("{}g", "a".repeat(63))));
    assert!(is_valid_noise_seed_hex(&seed_a.to_ascii_uppercase()));

    // Domain separation & case-insensitivity on seed hex.
    let canvas_a = derive_domain_seed(&seed_a, "canvas");
    let canvas_a_upper = derive_domain_seed(&seed_a.to_ascii_uppercase(), "canvas");
    let webgl_a = derive_domain_seed(&seed_a, "webgl");
    let audio_a = derive_domain_seed(&seed_a, "audio");
    let rects_a = derive_domain_seed(&seed_a, "client_rects");
    let canvas_b = derive_domain_seed(&seed_b, "canvas");
    assert_eq!(canvas_a, canvas_a_upper);
    assert_ne!(canvas_a, webgl_a);
    assert_ne!(canvas_a, audio_a);
    assert_ne!(canvas_a, rects_a);
    assert_ne!(canvas_a, canvas_b);

    // MediaDeviceId format (64 lowercase hex chars), stability, and uniqueness.
    let mic0_a = derive_stable_media_device_id(&seed_a, "audioinput", 0);
    let mic1_a = derive_stable_media_device_id(&seed_a, "audioinput", 1);
    let spk0_a = derive_stable_media_device_id(&seed_a, "audiooutput", 0);
    let mic0_b = derive_stable_media_device_id(&seed_b, "audioinput", 0);
    assert_eq!(mic0_a.len(), 64);
    assert!(mic0_a.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert_eq!(mic0_a, derive_stable_media_device_id(&seed_a, "AUDIOINPUT", 0));
    assert_ne!(mic0_a, mic1_a);
    assert_ne!(mic0_a, spk0_a);
    assert_ne!(mic0_a, mic0_b);

    let sub = derive_sub_seed_hex(&seed_a, "media_group");
    assert!(is_valid_noise_seed_hex(&sub));

    // Noise bounds & determinism.
    for idx in 0..64u64 {
        let u = deterministic_unit_f64(canvas_a, idx);
        assert!((0.0..1.0).contains(&u));
        assert_eq!(u, deterministic_unit_f64(canvas_a, idx));
        let s = deterministic_signed_noise(canvas_a, idx, 0.0005);
        assert!((-0.0005..=0.0005).contains(&s));
    }
    assert_eq!(deterministic_signed_noise(canvas_a, 0, -1.0), 0.0);
    assert_eq!(deterministic_signed_noise(canvas_a, 0, f64::NAN), 0.0);
}

#[test]
fn serde_round_trip_and_cdp_client_hints_json() {
    let seed = sample_seed();
    let mut profile =
        instantiate_template("macos_15_m3_pro", "p-serde", "Mac M3 Pro", 156, &seed).unwrap();
    profile.tags = vec!["us-east".into(), "bot-fleet".into()];
    profile.proxy = ProxyProfileSpec {
        protocol: ProxyProtocol::Socks5,
        host: "proxy.example.com".into(),
        port: 1080,
        credential_ref: Some("fabushi.proxy.p-serde".into()),
        has_credentials: true,
        bypass_list: vec!["*.internal.example".into()],
        remote_dns: true,
        fail_closed: true,
    };

    let json = serde_json::to_string(&profile).unwrap();
    let parsed: FingerprintProfileSpec = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, profile);
    assert_eq!(
        profile.proxy.display_redacted(),
        "socks5://proxy.example.com:1080 auth=vault"
    );

    let cdp = profile.client_hints.to_cdp_json();
    assert_eq!(cdp["platform"], "macOS");
    assert_eq!(cdp["platformVersion"], "15.2.0");
    assert_eq!(cdp["architecture"], "arm");
    assert_eq!(cdp["bitness"], "64");
    assert_eq!(cdp["mobile"], false);
    assert_eq!(cdp["formFactors"][0], "Desktop");
    assert!(cdp["fullVersionList"].as_array().unwrap().len() == 3);
    assert_eq!(OsFamily::parse_loose("Darwin"), Some(OsFamily::MacOs));
    assert_eq!(OsFamily::parse_loose("win64"), Some(OsFamily::Windows));
    assert_eq!(OsFamily::parse_loose("unknown"), None);
}

#[test]
fn auditor_detects_os_gpu_headless_screen_hardware_font_and_webrtc_inconsistencies() {
    let seed = sample_seed();

    // 1. Headless UA + SwiftShader GPU + macOS with NVIDIA/Direct3D
    let mut p = instantiate_template("macos_15_m3_pro", "p-bad-1", "Bad", 156, &seed).unwrap();
    p.user_agent = p.user_agent.replace("Chrome/", "HeadlessChrome/");
    p.webgl.unmasked_renderer = "Google SwiftShader".into();
    let r = audit_fingerprint_profile(&p, 156, None);
    assert_eq!(r.grade, AuditGrade::Critical);
    assert!(r.findings.iter().any(|f| f.code == "FP_HEADLESS_TOKEN_LEAK"));
    assert!(r.findings.iter().any(|f| f.code == "FP_WEBGL_HEADLESS_RENDERER"));

    // 2. macOS + NVIDIA Direct3D11 + Win32 platform + Windows fonts + touch points
    let mut p2 = instantiate_template("macos_15_m3_pro", "p-bad-2", "Bad2", 156, &seed).unwrap();
    p2.platform = "Win32".into();
    p2.client_hints.platform = "Windows".into();
    p2.webgl.unmasked_vendor = "Google Inc. (NVIDIA)".into();
    p2.webgl.unmasked_renderer = "ANGLE (NVIDIA, RTX 4060 Direct3D11)".into();
    p2.hardware.max_touch_points = 5;
    p2.fonts.os_standard_pack = "windows_11_standard".into();
    p2.fonts.allowed_families = standard_font_families_for_os(OsFamily::Windows);
    let r2 = audit_fingerprint_profile(&p2, 156, None);
    assert_eq!(r2.grade, AuditGrade::Critical);
    for expected_code in [
        "FP_OS_PLATFORM_MISMATCH",
        "FP_OS_CLIENT_HINTS_PLATFORM_MISMATCH",
        "FP_WEBGL_OS_MISMATCH",
        "FP_HARDWARE_MACOS_TOUCH_IMPOSSIBLE",
        "FP_FONTS_PACK_OS_MISMATCH",
        "FP_FONTS_OS_MISMATCH",
    ] {
        assert!(
            r2.findings.iter().any(|f| f.code == expected_code),
            "missing expected finding {expected_code}; got {:?}",
            r2.findings
        );
    }

    // 3. Windows + Apple M3 GPU + macOS Apple Color Emoji
    let mut p3 =
        instantiate_template("win11_desktop_rtx4060", "p-bad-3", "Bad3", 156, &seed).unwrap();
    p3.webgl.unmasked_vendor = "Google Inc. (Apple)".into();
    p3.webgl.unmasked_renderer = "ANGLE (Apple, ANGLE Metal Renderer: Apple M3 Pro)".into();
    p3.fonts.allowed_families.push("Apple Color Emoji".into());
    let r3 = audit_fingerprint_profile(&p3, 156, None);
    assert!(r3.findings.iter().any(|f| f.code == "FP_WEBGL_OS_MISMATCH"));
    assert!(r3.findings.iter().any(|f| f.code == "FP_FONTS_OS_MISMATCH"));

    // 4. Desktop screen OSR giveaways + unrealistic hardware + missing GREASE
    let mut p4 =
        instantiate_template("linux_ubuntu_mesa_uhd", "p-bad-4", "Bad4", 156, &seed).unwrap();
    p4.screen.avail_y = 0;
    p4.screen.avail_height = p4.screen.height;
    p4.screen.chrome_top_inset = 0;
    p4.hardware.hardware_concurrency = 7;
    p4.hardware.device_memory_gb = 16.0;
    p4.client_hints.brands = vec![UserAgentBrandSpec {
        brand: "Chromium".into(),
        version: "156".into(),
    }];
    let r4 = audit_fingerprint_profile(&p4, 156, None);
    for expected_code in [
        "FP_SCREEN_NO_OS_CHROME_INSET",
        "FP_SCREEN_CHROME_INSET_TOO_SMALL",
        "FP_HARDWARE_CONCURRENCY_UNREALISTIC",
        "FP_HARDWARE_MEMORY_UNCLAMPED",
        "FP_CH_UA_BRANDS_INCOMPLETE",
    ] {
        assert!(
            r4.findings.iter().any(|f| f.code == expected_code),
            "missing expected finding {expected_code}; got {:?}",
            r4.findings
        );
    }

    // 5. Proxied profile with WebRtcPolicyMode::ReplacePublicIp triggers leak finding,
    // while DisableNonProxiedUdp passes cleanly!
    let mut p5 =
        instantiate_template("win11_laptop_iris_xe", "p-proxy", "Proxied", 156, &seed).unwrap();
    p5.proxy = ProxyProfileSpec {
        protocol: ProxyProtocol::Socks5,
        host: "us-east.residential-proxy.example".into(),
        port: 1080,
        credential_ref: Some("vault.proxy.p-proxy".into()),
        has_credentials: true,
        bypass_list: Vec::new(),
        remote_dns: true,
        fail_closed: true,
    };
    p5.webrtc_mode = WebRtcPolicyMode::ReplacePublicIp;
    let r5_leak = audit_fingerprint_profile(&p5, 156, None);
    assert!(
        r5_leak
            .findings
            .iter()
            .any(|f| f.code == "FP_WEBRTC_PROXY_LEAK_RISK")
    );
    p5.webrtc_mode = WebRtcPolicyMode::DisableNonProxiedUdp;
    let r5_ok = audit_fingerprint_profile(&p5, 156, None);
    assert_eq!(r5_ok.score, 100);
    assert_eq!(r5_ok.grade, AuditGrade::Excellent);

    // 6. All noise disabled emits Info only (does not tank score).
    p5.canvas_mode = NoiseMode::Off;
    p5.webgl.noise_mode = NoiseMode::Off;
    p5.audio_mode = NoiseMode::Off;
    p5.client_rects_mode = NoiseMode::Off;
    let r5_info = audit_fingerprint_profile(&p5, 156, None);
    assert_eq!(r5_info.score, 100);
    assert!(
        r5_info
            .findings
            .iter()
            .any(|f| f.code == "FP_ALL_NOISE_DISABLED" && f.severity == AuditSeverity::Info)
    );
}

#[test]
fn auditor_checks_locale_geo_and_live_exit_ip_geo_alignment() {
    let seed = sample_seed();
    let mut p =
        instantiate_template("macos_15_m3_pro", "p-geo", "GeoTest", 156, &seed).unwrap();
    p.locale_geo.latitude = Some(40.7128);
    p.locale_geo.longitude = Some(-74.0060);
    p.locale_geo.accuracy_meters = Some(45.0);

    // Matching New York exit IP (even with legacy IANA alias US/Eastern) passes 100/100.
    let ny_hint = ExitGeoHint {
        exit_ip: Some("203.0.113.10".into()),
        country_code: Some("US".into()),
        timezone: Some("US/Eastern".into()),
        locale: Some("en-US".into()),
        latitude: Some(40.7580),
        longitude: Some(-73.9855),
    };
    let ok = audit_fingerprint_profile(&p, 156, Some(&ny_hint));
    assert_eq!(ok.score, 100, "unexpected findings: {:?}", ok.findings);
    assert_eq!(ok.grade, AuditGrade::Excellent);

    // Mismatched Tokyo exit IP flags timezone, locale, AND coordinate distance!
    let tokyo_hint = ExitGeoHint {
        exit_ip: Some("198.51.100.25".into()),
        country_code: Some("JP".into()),
        timezone: Some("Asia/Tokyo".into()),
        locale: Some("ja-JP".into()),
        latitude: Some(35.6762),
        longitude: Some(139.6503),
    };
    let bad = audit_fingerprint_profile(&p, 156, Some(&tokyo_hint));
    assert!(bad.findings.iter().any(|f| f.code == "FP_EXIT_TIMEZONE_MISMATCH"));
    assert!(bad.findings.iter().any(|f| f.code == "FP_EXIT_LOCALE_MISMATCH"));
    assert!(bad.findings.iter().any(|f| f.code == "FP_EXIT_GEO_DISTANCE_MISMATCH"));
    assert!(bad.has_blocking_issues());

    // Internal locale/language/accept_language contradictions.
    p.locale_geo.languages = vec!["fr-FR".into()];
    p.locale_geo.accept_language = "de-DE,de;q=0.9".into();
    p.locale_geo.latitude = Some(95.0);
    let broken = audit_fingerprint_profile(&p, 156, None);
    assert!(broken.findings.iter().any(|f| f.code == "FP_LOCALE_LANGUAGES_MISMATCH"));
    assert!(broken.findings.iter().any(|f| f.code == "FP_ACCEPT_LANGUAGE_MISMATCH"));
    assert!(broken.findings.iter().any(|f| f.code == "FP_GEOLOCATION_OUT_OF_RANGE"));
}

#[test]
fn validate_account_proxy_spec_enforces_ssrf_remote_dns_fail_closed_and_vault_hygiene() {
    // Valid cases.
    assert_eq!(validate_account_proxy_spec(&ProxyProfileSpec::direct()), Ok(()));

    let valid_socks = ProxyProfileSpec {
        protocol: ProxyProtocol::Socks5,
        host: "gw1.residential-net.example".into(),
        port: 1080,
        credential_ref: Some("fabushi.proxy.acc-1".into()),
        has_credentials: true,
        bypass_list: vec!["example.org".into()],
        remote_dns: true,
        fail_closed: true,
    };
    assert_eq!(validate_account_proxy_spec(&valid_socks), Ok(()));

    // Public IPv4 and public IPv6 literals are allowed.
    let mut pub_v4 = valid_socks.clone();
    pub_v4.host = "1.1.1.1".into();
    assert_eq!(validate_account_proxy_spec(&pub_v4), Ok(()));

    let mut pub_v6 = valid_socks.clone();
    pub_v6.host = "2606:4700:4700::1111".into();
    assert_eq!(validate_account_proxy_spec(&pub_v6), Ok(()));

    let mut pub_v6_bracket = valid_socks.clone();
    pub_v6_bracket.host = "[2606:4700:4700::1111]".into();
    assert_eq!(validate_account_proxy_spec(&pub_v6_bracket), Ok(()));

    // Explicit LoopbackTunnel accepts strict loopback IPs only.
    let valid_tunnel = ProxyProfileSpec {
        protocol: ProxyProtocol::LoopbackTunnel,
        host: "127.0.0.1".into(),
        port: 18080,
        credential_ref: Some("fabushi.tunnel.local-1".into()),
        has_credentials: true,
        bypass_list: Vec::new(),
        remote_dns: true,
        fail_closed: true,
    };
    assert_eq!(validate_account_proxy_spec(&valid_tunnel), Ok(()));

    let mut bad_tunnel = valid_tunnel.clone();
    bad_tunnel.host = "localhost".into();
    assert_eq!(
        validate_account_proxy_spec(&bad_tunnel),
        Err(ProxyValidationError::LoopbackTunnelRequiresStrictLoopbackIp)
    );

    // SSRF / non-public / non-canonical IP hosts MUST be blocked on Http/Https/Socks5.
    let blocked_hosts = [
        "127.0.0.1",
        "localhost",
        "sub.localhost",
        "127.1",
        "0x7f000001",
        "0177.0.0.1",
        "2130706433",
        "0.0.0.0",
        "10.0.0.1",
        "172.16.0.5",
        "192.168.1.1",
        "100.64.0.1",
        "169.254.169.254",
        "::1",
        "[::1]",
        "[::ffff:127.0.0.1]",
        "fd00:ec2::254",
        "fe80::1",
        "metadata.goog",
        "compute.metadata.goog",
        "proxy.internal",
        "router.local",
        "box.lan",
    ];
    for proto in [ProxyProtocol::Http, ProxyProtocol::Https, ProxyProtocol::Socks5] {
        for host in blocked_hosts {
            let mut s = valid_socks.clone();
            s.protocol = proto;
            s.host = host.into();
            assert_eq!(
                validate_account_proxy_spec(&s),
                Err(ProxyValidationError::NonPublicHostBlocked),
                "expected {proto:?} host '{host}' to be blocked"
            );
        }
    }

    // Control chars / embedded credentials in host rejected.
    for bad_host in [
        "user:pass@proxy.example.com",
        "http://proxy.example.com",
        "proxy.example.com\r\n",
        "proxy.example.com/path",
    ] {
        let mut s = valid_socks.clone();
        s.host = bad_host.into();
        assert_eq!(
            validate_account_proxy_spec(&s),
            Err(ProxyValidationError::InvalidHostSyntax)
        );
    }

    // Remote DNS and fail-closed mandatory on public proxies.
    let mut no_rdns = valid_socks.clone();
    no_rdns.remote_dns = false;
    assert_eq!(
        validate_account_proxy_spec(&no_rdns),
        Err(ProxyValidationError::RemoteDnsRequired)
    );

    let mut no_fc = valid_socks.clone();
    no_fc.fail_closed = false;
    assert_eq!(
        validate_account_proxy_spec(&no_fc),
        Err(ProxyValidationError::FailClosedRequired)
    );

    // Credential hygiene & bypass list injection defense.
    let mut missing_ref = valid_socks.clone();
    missing_ref.credential_ref = None;
    assert_eq!(
        validate_account_proxy_spec(&missing_ref),
        Err(ProxyValidationError::MissingCredentialRef)
    );

    let mut leaky_ref = valid_socks.clone();
    leaky_ref.credential_ref = Some("user:secret@host".into());
    assert_eq!(
        validate_account_proxy_spec(&leaky_ref),
        Err(ProxyValidationError::InvalidCredentialRef)
    );

    let mut bad_bypass = valid_socks.clone();
    bad_bypass.bypass_list = vec!["ok.com;evil.com".into()];
    assert_eq!(
        validate_account_proxy_spec(&bad_bypass),
        Err(ProxyValidationError::InvalidBypassEntry)
    );

    // Direct profile with lingering host/port rejected.
    let mut dirty_direct = ProxyProfileSpec::direct();
    dirty_direct.host = "proxy.example.com".into();
    assert_eq!(
        validate_account_proxy_spec(&dirty_direct),
        Err(ProxyValidationError::DirectProfileHasEndpoint)
    );
}

#[test]
fn chromium_ua_brands_rotate_grease_and_match_major() {
    let (b136, f136) = build_chromium_ua_brands(136);
    let (b156, f156) = build_chromium_ua_brands(156);
    assert_eq!(b136.len(), 3);
    assert_eq!(f136.len(), 3);
    assert_eq!(b156.len(), 3);
    assert_eq!(f156.len(), 3);
    assert!(b136.iter().any(|b| b.brand == "Chromium" && b.version == "136"));
    assert!(b156.iter().any(|b| b.brand == "Google Chrome" && b.version == "156"));
    assert!(f156.iter().any(|b| b.brand == "Chromium" && b.version == "156.0.0.0"));
}

#[test]
fn build_fingerprint_cdp_commands_covers_desktop_mobile_and_geo_overrides() {
    let seed = sample_seed();
    let desktop =
        instantiate_template("macos_15_m3_pro", "p-cdp-mac", "Mac", 156, &seed).unwrap();
    let cmds: Vec<CdpOverrideCommand> = build_fingerprint_cdp_commands(&desktop);

    let methods: Vec<&str> = cmds.iter().map(|c| c.method).collect();
    assert_eq!(
        methods,
        vec![
            "Emulation.setUserAgentOverride",
            "Emulation.setTimezoneOverride",
            "Emulation.setLocaleOverride",
            "Emulation.setHardwareConcurrencyOverride",
            "Emulation.setTouchEmulationEnabled",
            "Network.setExtraHTTPHeaders",
        ]
    );

    assert_eq!(cmds[0].params["userAgent"], desktop.user_agent);
    assert_eq!(cmds[0].params["platform"], "MacIntel");
    assert_eq!(cmds[0].params["acceptLanguage"], "en-US,en;q=0.9");
    assert_eq!(cmds[0].params["userAgentMetadata"], desktop.client_hints.to_cdp_json());
    assert_eq!(cmds[1].params["timezoneId"], "America/New_York");
    assert_eq!(cmds[2].params["locale"], "en-US");
    assert_eq!(cmds[3].params["hardwareConcurrency"], 12);
    assert_eq!(cmds[4].params["enabled"], false);
    assert_eq!(cmds[5].params["headers"]["Accept-Language"], "en-US,en;q=0.9");

    // Mobile profile with explicit geolocation emits all 7 commands including touch & geo.
    let mut mobile =
        instantiate_template("android_pixel9_mobile", "p-cdp-mob", "Pixel", 156, &seed).unwrap();
    mobile.locale_geo.latitude = Some(35.6762);
    mobile.locale_geo.longitude = Some(139.6503);
    mobile.locale_geo.accuracy_meters = Some(30.0);
    let m_cmds = build_fingerprint_cdp_commands(&mobile);
    assert!(m_cmds.iter().any(|c| {
        c.method == "Emulation.setGeolocationOverride"
            && c.params["latitude"] == 35.6762
            && c.params["longitude"] == 139.6503
            && c.params["accuracy"] == 30.0
    }));
    assert!(m_cmds.iter().any(|c| {
        c.method == "Emulation.setTouchEmulationEnabled"
            && c.params["enabled"] == true
            && c.params["maxTouchPoints"] == 5
    }));
}

#[test]
fn build_fingerprint_stealth_js_is_deterministic_isolated_escaped_and_brand_free() {
    let seed_a = derive_seed_hex_from_bytes(b"stealth-profile-a");
    let seed_b = derive_seed_hex_from_bytes(b"stealth-profile-b");

    let mut prof_a =
        instantiate_template("win11_desktop_rtx4060", "p-js-a", "Win A", 156, &seed_a).unwrap();
    let prof_b =
        instantiate_template("win11_desktop_rtx4060", "p-js-b", "Win B", 156, &seed_b).unwrap();

    let js_a1 = build_fingerprint_stealth_js(&prof_a);
    let js_a2 = build_fingerprint_stealth_js(&prof_a);
    let js_b = build_fingerprint_stealth_js(&prof_b);

    assert_eq!(js_a1, js_a2, "stealth JS must be byte-identical for same profile");
    assert_ne!(js_a1, js_b, "distinct seeds must produce distinct stealth payloads");
    assert!(js_a1.starts_with("(function(cfg){"));
    assert!(!js_a1.contains("__CONFIG_JSON__"));

    // Never expose internal brand/stealth keywords inside page-injected JavaScript.
    let lower = js_a1.to_ascii_lowercase();
    for forbidden in ["fabushi", "opencode", "hermes", "antidetect", "stealth", "puppeteer"] {
        assert!(
            !lower.contains(forbidden),
            "stealth JS must not expose marker '{forbidden}'"
        );
    }

    // Verify escaping of `<` and JS line separators, plus NoiseMode::Off and WebRtc::Disabled.
    prof_a.webgl.unmasked_renderer = "ANGLE </script>\u{2028}\u{2029} RTX".into();
    prof_a.canvas_mode = NoiseMode::Off;
    prof_a.webrtc_mode = WebRtcPolicyMode::Disabled;
    let escaped = build_fingerprint_stealth_js(&prof_a);
    assert!(!escaped.contains("</script>"));
    assert!(escaped.contains("\\u003c/script>"));
    assert!(escaped.contains("\"canvasNoise\":false"));
    assert!(escaped.contains("\"disableWebRtc\":true"));
}

