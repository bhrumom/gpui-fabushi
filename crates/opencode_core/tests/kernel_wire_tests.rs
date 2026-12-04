use std::collections::BTreeSet;

use opencode_core::kernel::{
    CommandEntry, CommandRegistry, DialogSize, EscapeBand, HostOs, KeyBand, KeyBind, KeyChord,
    KeyCode, Keymap, Modifiers, OutboxEntry, OutboxStatus, OverlayGraphError, OverlaySpec,
    OverlayStack, PriorityWriteRouter, VisualLayer, WireError, WireKind, WriteLane,
    classify_http_response, fuzzy_score,
};
use opencode_core::state_machine::Attempt;

#[test]
fn overlay_stack_kahn_toposort_layers_bands_and_cycle_detection() {
    assert_eq!(VisualLayer::ALL.len(), 10);
    for pair in VisualLayer::ALL.windows(2) {
        assert!(pair[0].rank() < pair[1].rank());
        assert!(pair[0] < pair[1]);
    }

    let mut stack = OverlayStack::new();
    stack
        .register(OverlaySpec::new(
            "toast",
            VisualLayer::Toast,
            KeyBand::Low,
            EscapeBand::Fallback,
        ))
        .unwrap()
        .register(OverlaySpec::new(
            "modal_base",
            VisualLayer::Modal,
            KeyBand::Modal,
            EscapeBand::Chrome,
        ))
        .unwrap()
        .register(
            OverlaySpec::new(
                "modal_child",
                VisualLayer::Modal,
                KeyBand::Modal,
                EscapeBand::Chrome,
            )
            .after(["modal_base"]),
        )
        .unwrap()
        .register(OverlaySpec::new(
            "palette",
            VisualLayer::CommandPalette,
            KeyBand::Popup,
            EscapeBand::Chrome,
        ))
        .unwrap();

    let mut compiled = stack.build().expect("valid overlay DAG");
    assert_eq!(
        compiled.all_paint_order(),
        &["modal_base", "modal_child", "palette", "toast"]
    );

    let active: BTreeSet<String> = ["toast", "modal_base", "modal_child"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(
        compiled.paint_order(&active),
        vec!["modal_base", "modal_child", "toast"]
    );
    // modal_child was stacked after modal_base in the same band -> intercepts first!
    assert_eq!(
        compiled.key_dispatch_order(&active),
        vec!["modal_child", "modal_base", "toast"]
    );
    assert_eq!(compiled.top_escape_target(&active), Some("modal_child"));

    // Activating CommandPalette (Popup / Chrome / higher layer) takes Escape & Key priority.
    assert!(compiled.activate("modal_base"));
    assert!(compiled.activate("palette"));
    assert_eq!(compiled.active_top_escape_target(), Some("palette"));
    assert_eq!(
        compiled.active_key_dispatch_order(),
        vec!["palette", "modal_base"]
    );

    // Missing dependency error.
    let mut missing = OverlayStack::new();
    missing
        .register(
            OverlaySpec::new(
                "a",
                VisualLayer::Modal,
                KeyBand::Modal,
                EscapeBand::Chrome,
            )
            .after(["ghost"]),
        )
        .unwrap();
    assert!(matches!(
        missing.build(),
        Err(OverlayGraphError::MissingDependency {
            overlay_id,
            missing_dep,
        }) if overlay_id == "a" && missing_dep == "ghost"
    ));

    // Cycle detection error.
    let mut cyclic = OverlayStack::new();
    cyclic
        .register(
            OverlaySpec::new("a", VisualLayer::Modal, KeyBand::Modal, EscapeBand::Chrome)
                .after(["b"]),
        )
        .unwrap()
        .register(
            OverlaySpec::new("b", VisualLayer::Modal, KeyBand::Modal, EscapeBand::Chrome)
                .after(["a"]),
        )
        .unwrap();
    assert!(matches!(
        cyclic.build(),
        Err(OverlayGraphError::CycleDetected { involved }) if involved == vec!["a", "b"]
    ));
}

#[test]
fn command_registry_gap_ordering_and_fuzzy_ranking() {
    let mut reg = CommandRegistry::new();
    reg.register(CommandEntry {
        id: "session.new".into(),
        title: "New Session".into(),
        slash_alias: Some("/new".into()),
        category: "session".into(),
        order: 100,
        shortcut_hint: Some("⌘N".into()),
        keywords: vec!["chat".into(), "start".into()],
    });
    reg.register(CommandEntry {
        id: "app.settings".into(),
        title: "Settings".into(),
        slash_alias: Some("/settings".into()),
        category: "app".into(),
        order: 200,
        shortcut_hint: Some("⌘,".into()),
        keywords: vec!["preferences".into()],
    });
    reg.register(CommandEntry {
        id: "app.preset_settings".into(),
        title: "Preset Settings".into(),
        slash_alias: None,
        category: "app".into(),
        order: 300,
        shortcut_hint: None,
        keywords: vec![],
    });
    reg.register(CommandEntry {
        id: "tools.reset".into(),
        title: "Reset Cache".into(),
        slash_alias: None,
        category: "tools".into(),
        order: 400,
        shortcut_hint: None,
        keywords: vec![],
    });
    reg.register(CommandEntry {
        id: "tools.scattered".into(),
        title: "Awesome Items".into(),
        slash_alias: None,
        category: "tools".into(),
        order: 500,
        shortcut_hint: None,
        keywords: vec![],
    });

    let listed: Vec<&str> = reg.list().into_iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        listed,
        vec![
            "session.new",
            "app.settings",
            "app.preset_settings",
            "tools.reset",
            "tools.scattered"
        ]
    );
    assert_eq!(reg.find_by_slash("new").unwrap().id, "session.new");
    assert_eq!(reg.find_by_slash("/settings").unwrap().id, "app.settings");
    assert_eq!(reg.list_by_category("app").len(), 2);

    // Fuzzy hierarchy: exact > prefix > word-boundary > acronym > contiguous > scattered subsequence.
    let (s_exact, _) = fuzzy_score("set", "Set").unwrap();
    let (s_prefix, _) = fuzzy_score("set", "Settings").unwrap();
    let (s_word, idx_word) = fuzzy_score("set", "Preset Settings").unwrap();
    let (s_acronym, _) = fuzzy_score("set", "Super Extra Text").unwrap();
    let (s_contig, _) = fuzzy_score("set", "Reset Cache").unwrap();
    let (s_subseq, _) = fuzzy_score("set", "Awesome Items").unwrap();
    assert!(s_exact > s_prefix);
    assert!(s_prefix > s_word);
    assert!(s_word > s_acronym);
    assert!(s_acronym > s_contig);
    assert!(s_contig > s_subseq);
    // DP picks word-boundary "Settings" (index 7..=9) instead of "Preset" (index 3..=5).
    assert_eq!(idx_word, vec![7, 8, 9]);

    let matches = reg.search("set", None);
    let ranked_ids: Vec<&str> = matches.iter().map(|m| m.entry.id.as_str()).collect();
    assert_eq!(
        ranked_ids,
        vec![
            "app.settings",
            "app.preset_settings",
            "tools.reset",
            "tools.scattered"
        ]
    );
}

#[test]
fn keymap_per_os_overrides_conflicts_and_terminal_scoping() {
    for os in [HostOs::MacOs, HostOs::Linux, HostOs::Windows] {
        let km = Keymap::for_os(os);
        assert!(
            km.all_conflicts().is_empty(),
            "default keymap for {os:?} must have zero conflicts"
        );
    }

    let mut mac = Keymap::for_os(HostOs::MacOs);
    assert_eq!(mac.format_binding(KeyBind::CommandPalette), "⌘K");
    assert_eq!(mac.format_binding(KeyBind::Interrupt), "⌃C");
    assert_eq!(mac.format_binding(KeyBind::AutoAcceptToggle), "⇧⌘A");

    let linux = Keymap::for_os(HostOs::Linux);
    assert_eq!(linux.format_binding(KeyBind::CommandPalette), "Ctrl+K");
    // On Linux, "Ctrl+K" normalizes identically to "Mod+K".
    let parsed_ctrl_k = KeyChord::parse_for_os("Ctrl+K", HostOs::Linux).unwrap();
    assert_eq!(linux.lookup(&parsed_ctrl_k), vec![KeyBind::CommandPalette]);

    // Override & conflict detection.
    let mod_o = KeyChord::parse("Mod+O").unwrap();
    assert_eq!(
        mac.conflicts_for(KeyBind::CommandPalette, &mod_o),
        vec![KeyBind::QuickOpen]
    );
    mac.set_override(KeyBind::CommandPalette, mod_o);
    assert_eq!(mac.all_conflicts().len(), 1);
    assert!(mac.clear_override(KeyBind::CommandPalette));
    assert!(mac.all_conflicts().is_empty());

    // Terminal scoping: terminal keeps Ctrl+C, Ctrl+B, Tab; shell keeps Cmd+K, Settings.
    assert!(!mac.takes_from_pane(KeyBind::Interrupt, true));
    assert!(!mac.takes_from_pane(KeyBind::BackgroundTask, true));
    assert!(!mac.takes_from_pane(KeyBind::AgentCycle, true));
    assert!(mac.takes_from_pane(KeyBind::CommandPalette, true));
    assert!(mac.takes_from_pane(KeyBind::Settings, true));
    assert!(mac.takes_from_pane(KeyBind::Interrupt, false));

    // If user remaps CommandPalette onto raw Ctrl+C, terminal keeps Ctrl+C.
    let ctrl_c = KeyChord::new(
        Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
        KeyCode::Char('c'),
    );
    mac.set_override(KeyBind::CommandPalette, ctrl_c);
    assert!(!mac.takes_from_pane(KeyBind::CommandPalette, true));
}

#[test]
fn dialog_size_exact_presets() {
    assert_eq!(DialogSize::Normal.dimensions(), Some((480, 368)));
    assert_eq!(DialogSize::Tall.dimensions(), Some((480, 600)));
    assert_eq!(DialogSize::Large.dimensions(), Some((680, 600)));
    assert_eq!(DialogSize::XLarge.dimensions(), Some((880, 680)));
    assert_eq!(DialogSize::Fullscreen.dimensions(), None);
    assert!(DialogSize::Fullscreen.is_fullscreen());
}

#[test]
fn priority_write_router_and_wire_error_classification() {
    let mut router: PriorityWriteRouter<&str> = PriorityWriteRouter::new();
    router.enqueue(WriteLane::Session("s1".into()), "prompt-1");
    router.enqueue(WriteLane::Session("s1".into()), "prompt-2");
    router.enqueue(WriteLane::Control("s1".into()), "interrupt");
    router.enqueue(WriteLane::Control("s2".into()), "permission-reply");

    assert_eq!(router.control_len(), 2);
    assert_eq!(router.session_len(), 2);

    // Control ALWAYS dequeues before Session (FIFO within class).
    assert_eq!(router.pop_next().unwrap().payload, "interrupt");
    assert_eq!(router.pop_next().unwrap().payload, "permission-reply");
    assert_eq!(router.pop_next().unwrap().payload, "prompt-1");
    assert_eq!(router.pop_next().unwrap().payload, "prompt-2");
    assert!(router.is_empty());

    // Captive portal 302 redirect.
    let redir = classify_http_response(
        302,
        Some("text/html"),
        "",
        Some("https://wifi.portal.local/login"),
    )
    .expect("302 must be classified as Redirected");
    assert!(redir.intercepted());
    assert!(!redir.failed_for_sure());
    assert!(!redir.transient());
    assert!(matches!(
        redir.kind,
        WireKind::Redirected { location: Some(ref l) } if l == "https://wifi.portal.local/login"
    ));

    // HTML login page returned with HTTP 200 on JSON endpoint.
    let html_200 = classify_http_response(
        200,
        Some("text/html; charset=utf-8"),
        "<!DOCTYPE html><html><body>Sign in</body></html>",
        None,
    )
    .expect("200 HTML must be classified as NotOpenCode");
    assert!(html_200.intercepted());
    assert!(matches!(html_200.kind, WireKind::NotOpenCode { .. }));

    // Valid 200 JSON -> None.
    assert!(
        classify_http_response(200, Some("application/json"), r#"{"ok":true}"#, None).is_none()
    );

    // 502 SkillLoadError -> definitive (failed_for_sure == true, transient == false).
    let skill_err = classify_http_response(
        502,
        Some("application/json"),
        r#"{"error":"SkillLoadError","skill":"rune-ui"}"#,
        None,
    )
    .expect("502 SkillLoadError");
    assert_eq!(
        skill_err.kind,
        WireKind::SkillLoadError {
            skill: "rune-ui".into()
        }
    );
    assert!(skill_err.failed_for_sure());
    assert!(!skill_err.transient());

    // Status taxonomy checks.
    assert!(WireError::new(WireKind::HttpStatus(400), "bad").failed_for_sure());
    assert!(!WireError::new(WireKind::HttpStatus(408), "timeout").failed_for_sure());
    assert!(WireError::new(WireKind::HttpStatus(408), "timeout").transient());
    assert!(!WireError::new(WireKind::HttpStatus(429), "rate").failed_for_sure());
    assert!(WireError::new(WireKind::HttpStatus(429), "rate").transient());
    assert!(WireError::new(WireKind::HttpStatus(503), "unavail").transient());
    assert!(WireError::new(WireKind::TimedOut, "t").transient());
    assert!(WireError::new(WireKind::Dropped, "d").transient());

    // OutboxEntry preserves prompt on transient/intercepted failures and marks definitive failures.
    let mut outbox = OutboxEntry {
        id: "ob-1".into(),
        session_id: "s1".into(),
        lane: WriteLane::Session("s1".into()),
        payload_json: "{}".into(),
        attempt: Attempt(1),
        created_at_ms: 100,
        updated_at_ms: 100,
        status: OutboxStatus::InFlight,
        last_error: None,
    };
    outbox.record_wire_error(html_200, 200);
    assert_eq!(outbox.status, OutboxStatus::NeedsReconcile);
    outbox.record_wire_error(skill_err, 300);
    assert_eq!(outbox.status, OutboxStatus::FailedDefinitive);
}
