use bot_browser::page_ledger::PageOrigin;
use bot_browser::round_status::{
    REUSE_HINT_PAGE_COUNT, RoundSpaceState, RoundSpaceStatus, RoundStatusPage, RoundStatusTracker,
    UnhandledPageNotice, format_round_status, format_unhandled_page_notices,
    sort_round_status_pages,
};

fn agent_page(label: &str, title: &str, target_id: &str, created_in_task: bool) -> RoundStatusPage {
    RoundStatusPage {
        label: label.to_string(),
        title: title.to_string(),
        target_id: target_id.to_string(),
        opened_by: PageOrigin::Agent,
        created_in_task,
    }
}

fn user_page(label: &str, title: &str, target_id: &str) -> RoundStatusPage {
    RoundStatusPage {
        label: label.to_string(),
        title: title.to_string(),
        target_id: target_id.to_string(),
        opened_by: PageOrigin::Unknown,
        created_in_task: false,
    }
}

#[test]
fn formats_single_and_multi_space_round_status_with_user_and_popup_tags() {
    let mut tracker = RoundStatusTracker::new();
    tracker.touch_space(7, "trip");
    tracker.record_space_status(
        7,
        RoundSpaceStatus {
            state: RoundSpaceState::Ready,
            pages: Some(vec![
                user_page("p4", "Login", "t4"),
                agent_page("p3", "Seat map", "t3", true),
                agent_page("p1", "Flights", "t1", true),
            ]),
            created_by_user: false,
        },
    );
    tracker.touch_space(12, "quotes");
    tracker.record_space_status(
        12,
        RoundSpaceStatus {
            state: RoundSpaceState::Closed,
            pages: None,
            created_by_user: false,
        },
    );

    let notices = vec![
        UnhandledPageNotice {
            space_id: 7,
            target_id: "t3".to_string(),
            label: "p3".to_string(),
            opener_label: Some("p1".to_string()),
            url: Some("https://airline.example/seats".to_string()),
        },
        UnhandledPageNotice {
            space_id: 99,
            target_id: "t99".to_string(),
            label: "p2".to_string(),
            opener_label: None,
            url: Some("https://other.example/popup".to_string()),
        },
    ];

    let formatted = format_round_status(&tracker, &notices);
    assert_eq!(
        formatted.line,
        r#"[7 "trip" ready: p1 "Flights", p3 "Seat map" (new from p1), p4 "Login" (user); 12 "quotes" closed]"#
    );
    assert_eq!(formatted.remaining_notices.len(), 1);
    assert_eq!(formatted.remaining_notices[0].space_id, 99);
    let notice_block = format_unhandled_page_notices(&formatted.remaining_notices);
    assert!(notice_block.contains("[fabushi-browser:pages]"));
    assert!(notice_block.contains("Unhandled page p2: https://other.example/popup"));
}

#[test]
fn emits_ram_reuse_hint_at_threshold_ignoring_user_and_preexisting_pages() {
    let mut tracker = RoundStatusTracker::new();
    tracker.touch_space(3, "research");

    // 4 agent-created pages + 2 user pages = below threshold (5).
    let mut pages = vec![
        agent_page("p1", "A", "t1", true),
        agent_page("p2", "B", "t2", true),
        agent_page("p3", "C", "t3", true),
        agent_page("p4", "D", "t4", true),
        user_page("p5", "User Tab", "t5"),
        agent_page("p6", "Kept Prior", "t6", false),
    ];
    tracker.record_space_status(
        3,
        RoundSpaceStatus {
            state: RoundSpaceState::Ready,
            pages: Some(pages.clone()),
            created_by_user: false,
        },
    );
    let below = tracker.format(&[]);
    assert!(!below.line.contains("to save RAM"));

    // Adding a 5th created_in_task page triggers the RAM reuse hint listing only those 5 pages.
    assert_eq!(REUSE_HINT_PAGE_COUNT, 5);
    pages.push(agent_page("p10", "E", "t10", true));
    tracker.add_page(3, agent_page("p10", "E", "t10", true));
    let at_threshold = tracker.format(&[]);
    assert!(at_threshold.line.contains("you opened 5 Pages (p1, p2, p3, p4, p10)"));
    assert!(at_threshold.line.contains("to save RAM"));
    assert!(!at_threshold.line.contains("p5,"));
}

#[test]
fn emits_kept_page_cleanup_hint_only_for_agent_created_finished_spaces() {
    let mut tracker = RoundStatusTracker::new();
    tracker.touch_space(5, "booking");
    tracker.record_space_status(
        5,
        RoundSpaceStatus {
            state: RoundSpaceState::Finished,
            pages: Some(vec![agent_page("p1", "Confirmation", "t1", true)]),
            created_by_user: false,
        },
    );
    let single = tracker.format(&[]);
    assert!(
        single.line.contains(
            "kept p1 for the user; when the user is done with it, claim the space and call finish({ keep: [] })"
        ),
        "unexpected line: {}",
        single.line
    );

    // User-created space omits the cleanup hint because the kept page stays with the user.
    let mut user_space_tracker = RoundStatusTracker::new();
    user_space_tracker.touch_space(6, "personal");
    user_space_tracker.record_space_status(
        6,
        RoundSpaceStatus {
            state: RoundSpaceState::Finished,
            pages: Some(vec![agent_page("p2", "Draft", "t2", true)]),
            created_by_user: true,
        },
    );
    let user_line = user_space_tracker.format(&[]);
    assert!(!user_line.line.contains("finish({ keep: [] })"));
}

#[test]
fn tracks_unknown_refresh_failure_control_boundary_and_ledger_sort_order() {
    let mut pages = vec![
        agent_page("p10", "Ten", "t10", true),
        agent_page("p2", "Two", "t2", true),
        agent_page("p1", "One", "t1", true),
    ];
    sort_round_status_pages(&mut pages);
    let labels: Vec<&str> = pages.iter().map(|p| p.label.as_str()).collect();
    assert_eq!(labels, vec!["p1", "p2", "p10"]);

    let mut tracker = RoundStatusTracker::new();
    tracker.touch_space(8, "ops");
    tracker.record_refresh_failure(8, "round status deadline reached");
    // Late writes after refresh failure are ignored until control boundary forgets status.
    tracker.record_space_status(
        8,
        RoundSpaceStatus {
            state: RoundSpaceState::Ready,
            pages: Some(vec![agent_page("p1", "Late", "t1", true)]),
            created_by_user: false,
        },
    );
    let failed = tracker.format(&[]);
    assert_eq!(
        failed.line,
        r#"[8 "ops" unknown (round status deadline reached, check listTaskSpaces())]"#
    );

    // After claim/takeover forgets status, fresh status is accepted.
    tracker.forget_space_status(8);
    tracker.record_space_status(
        8,
        RoundSpaceStatus {
            state: RoundSpaceState::UserControl,
            pages: None,
            created_by_user: false,
        },
    );
    let handed = tracker.format(&[]);
    assert_eq!(handed.line, r#"[8 "ops" user_control]"#);
}

#[test]
fn observed_page_removes_unhandled_notice_and_empty_tracker_returns_empty_line() {
    let mut tracker = RoundStatusTracker::new();
    assert!(tracker.is_empty());
    assert_eq!(tracker.format_line(&[]), None);

    tracker.touch_space(1, "default");
    tracker.record_space_status(
        1,
        RoundSpaceStatus {
            state: RoundSpaceState::Ready,
            pages: Some(vec![
                agent_page("p1", "Home", "t1", true),
                agent_page("p2", "Details", "t2", true),
            ]),
            created_by_user: false,
        },
    );
    tracker.record_unhandled_page(UnhandledPageNotice {
        space_id: 1,
        target_id: "t2".to_string(),
        label: "p2".to_string(),
        opener_label: Some("p1".to_string()),
        url: Some("https://example.com/details".to_string()),
    });
    tracker.mark_page_observed(1, "t2");
    let formatted = tracker.format_consuming_notices();
    assert_eq!(formatted.line, r#"[1 "default" ready: p1 "Home", p2 "Details"]"#);
    assert!(formatted.remaining_notices.is_empty());
}
