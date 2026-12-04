use std::collections::BTreeMap;

use opencode_core::state_machine::{
    Attempt, AttemptCounter, ConnectEffect, ConnectEvent, ConnectMachine, ConnectState, Delivery,
    FALLBACK_RETRY_AFTER_MS, FollowEffect, FollowEvent, FollowMachine, FollowState,
    FreeLimitEffect, FreeLimitEvent, FreeLimitMachine, FreeLimitState, GONE_SECS, LiveActivity,
    MAX_RETRY_AFTER_MS, MUTATION_TIMEOUT_SECS, MemorySweepEffect, MemorySweepEvent,
    MemorySweepMachine, MemorySweepState, QueueEffect, QueueEvent, QueueMachine, QueueMutationOp,
    QueueState, QueuedPrompt, RetryInfo, RunEvent, RunSignals, SWEEP_INTERVAL_SECS,
    SessionRunState, Ticket, UNDO_DOUBT_SECS, derive_live_activity,
};

fn make_prompt(id: &str, text: &str, delivery: Delivery) -> QueuedPrompt {
    QueuedPrompt {
        id: id.to_string(),
        text: text.to_string(),
        delivery,
        agent: Some("build".to_string()),
        model: Some("gpt-5".to_string()),
        enqueued_at_ms: 1_000,
    }
}

#[test]
fn attempt_counter_and_ticket_fencing() {
    let mut counter = AttemptCounter::new();
    assert_eq!(counter.current(), Attempt::ZERO);
    assert!(counter.is_stale(Attempt::ZERO));

    let a1 = counter.next();
    let a2 = counter.next();
    assert_eq!(a1, Attempt(1));
    assert_eq!(a2, Attempt(2));
    assert!(counter.is_stale(a1));
    assert!(counter.is_current(a2));

    let ticket = Ticket::new("fork", "sess-1", a2);
    assert!(ticket.is_current_for(&counter, "sess-1"));
    assert!(!ticket.is_current_for(&counter, "sess-2"));

    counter.invalidate();
    assert!(!ticket.is_current_for(&counter, "sess-1"));
    assert!(counter.is_stale(a2));
}

#[test]
fn queue_machine_delivery_ordering_and_editing_while_mutating() {
    assert_eq!(UNDO_DOUBT_SECS, 60);
    assert_eq!(GONE_SECS, 30);
    assert_eq!(MUTATION_TIMEOUT_SECS, 60);

    let mut q = QueueMachine::new();
    let fx1 = q.step(QueueEvent::Enqueue {
        prompt: make_prompt("p1", "first", Delivery::Queue),
        now_ms: 1_000,
    });
    let a1 = match &fx1[0] {
        QueueEffect::SendMutation { attempt, .. } => *attempt,
        other => panic!("expected SendMutation, got {other:?}"),
    };
    assert!(matches!(q.state(), QueueState::Mutating { attempt, .. } if *attempt == a1));

    // Begin editing p1 while enqueue mutation is STILL in flight -> EditingWhileMutating!
    let edit_fx = q.step(QueueEvent::BeginEdit {
        prompt_id: "p1".to_string(),
        composer_draft: Some("draft in composer".to_string()),
    });
    assert_eq!(edit_fx, vec![QueueEffect::LoadEditorText("first".to_string())]);
    assert!(matches!(
        q.state(),
        QueueState::EditingWhileMutating {
            prompt_id,
            draft_stash: Some(stash),
            attempt,
            ..
        } if prompt_id == "p1" && stash == "draft in composer" && *attempt == a1
    ));

    // Update edit text and commit while mutation a1 is still in flight.
    q.step(QueueEvent::UpdateEditText {
        text: "first edited".to_string(),
    });
    let commit_fx = q.step(QueueEvent::CommitEdit { now_ms: 1_500 });
    assert_eq!(
        commit_fx,
        vec![QueueEffect::RestoreComposerDraft(
            "draft in composer".to_string()
        )]
    );
    assert_eq!(q.items()[0].text, "first edited");
    assert!(matches!(q.state(), QueueState::Mutating { attempt, .. } if *attempt == a1));

    // When a1 settles, pending edit mutation is automatically dispatched with a2!
    let settle_fx = q.step(QueueEvent::MutationSucceeded { attempt: a1 });
    assert_eq!(settle_fx.len(), 1);
    let a2 = match &settle_fx[0] {
        QueueEffect::SendMutation {
            attempt,
            op: QueueMutationOp::Edit { prompt_id, new_text },
        } => {
            assert_eq!(prompt_id, "p1");
            assert_eq!(new_text, "first edited");
            *attempt
        }
        other => panic!("expected queued Edit mutation, got {other:?}"),
    };
    assert!(a2 > a1);
    // Stale a1 reply is rejected.
    let stale_fx = q.step(QueueEvent::MutationSucceeded { attempt: a1 });
    assert_eq!(stale_fx, vec![QueueEffect::StaleAttemptIgnored { attempt: a1 }]);
    q.step(QueueEvent::MutationSucceeded { attempt: a2 });
    assert_eq!(q.state(), &QueueState::Idle);

    // QueueFirst and Steer insert at head.
    let fx_first = q.step(QueueEvent::Enqueue {
        prompt: make_prompt("p2", "urgent", Delivery::QueueFirst),
        now_ms: 2_000,
    });
    let a3 = match &fx_first[0] {
        QueueEffect::SendMutation { attempt, .. } => *attempt,
        _ => unreachable!(),
    };
    q.step(QueueEvent::MutationSucceeded { attempt: a3 });
    let fx_steer = q.step(QueueEvent::Enqueue {
        prompt: make_prompt("p3", "steer now", Delivery::Steer),
        now_ms: 2_100,
    });
    let a4 = match &fx_steer[0] {
        QueueEffect::SendMutation { attempt, .. } => *attempt,
        _ => unreachable!(),
    };
    q.step(QueueEvent::MutationSucceeded { attempt: a4 });
    let ids: Vec<&str> = q.items().iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, vec!["p3", "p2", "p1"]);
}

#[test]
fn queue_machine_undo_doubt_gone_grace_timeout_and_revert_guard() {
    let mut q = QueueMachine::new();
    let fx = q.step(QueueEvent::Enqueue {
        prompt: make_prompt("p1", "keep me", Delivery::Queue),
        now_ms: 10_000,
    });
    let a1 = match fx[0] {
        QueueEffect::SendMutation { attempt, .. } => attempt,
        _ => unreachable!(),
    };
    q.step(QueueEvent::MutationSucceeded { attempt: a1 });

    // Reverted session blocks enqueue, reorder, edit, undo.
    q.step(QueueEvent::SetReverted(true));
    assert!(matches!(
        q.step(QueueEvent::Enqueue {
            prompt: make_prompt("p2", "blocked", Delivery::Queue),
            now_ms: 11_000,
        })[0],
        QueueEffect::BlockedByRevert { .. }
    ));
    assert!(matches!(
        q.step(QueueEvent::Reorder {
            ordered_ids: vec!["p1".into()],
            now_ms: 11_000,
        })[0],
        QueueEffect::BlockedByRevert { .. }
    ));
    assert!(matches!(
        q.step(QueueEvent::BeginEdit {
            prompt_id: "p1".into(),
            composer_draft: None,
        })[0],
        QueueEffect::BlockedByRevert { .. }
    ));
    assert_eq!(q.items().len(), 1);
    q.step(QueueEvent::SetReverted(false));

    // Undo fails ambiguously -> enters UNDO_DOUBT_SECS = 60s window.
    let undo_fx = q.step(QueueEvent::Undo {
        prompt_id: "p1".into(),
        now_ms: 20_000,
    });
    let a_undo = match undo_fx[0] {
        QueueEffect::SendMutation { attempt, .. } => attempt,
        _ => unreachable!(),
    };
    let fail_fx = q.step(QueueEvent::MutationFailed {
        attempt: a_undo,
        network_ambiguous: true,
        now_ms: 21_000,
        error: "connection dropped".into(),
    });
    assert!(fail_fx.is_empty());
    assert!(matches!(
        q.state(),
        QueueState::Mutating {
            doubt_until_ms: Some(81_000),
            ..
        }
    ));

    // Synced shows p1 absent from server_ids & delivered_ids -> confirmed cancelled & restored!
    let sync_fx = q.step(QueueEvent::Synced {
        server_ids: vec![],
        delivered_ids: vec![],
        now_ms: 25_000,
    });
    assert_eq!(
        sync_fx,
        vec![
            QueueEffect::UndoConfirmedRestored {
                prompt_id: "p1".into(),
                text: "keep me".into(),
            },
            QueueEffect::RestoreComposerDraft("keep me".into()),
        ]
    );
    assert!(q.items().is_empty());

    // Test UNDO_DOUBT reconciled as already delivered to transcript.
    let fx2 = q.step(QueueEvent::Enqueue {
        prompt: make_prompt("p2", "delivered prompt", Delivery::Queue),
        now_ms: 30_000,
    });
    let a2 = match fx2[0] {
        QueueEffect::SendMutation { attempt, .. } => attempt,
        _ => unreachable!(),
    };
    q.step(QueueEvent::MutationSucceeded { attempt: a2 });
    let u2 = q.step(QueueEvent::Undo {
        prompt_id: "p2".into(),
        now_ms: 31_000,
    });
    let au2 = match u2[0] {
        QueueEffect::SendMutation { attempt, .. } => attempt,
        _ => unreachable!(),
    };
    q.step(QueueEvent::MutationFailed {
        attempt: au2,
        network_ambiguous: true,
        now_ms: 31_500,
        error: "timeout".into(),
    });
    let deliv_fx = q.step(QueueEvent::Synced {
        server_ids: vec![],
        delivered_ids: vec!["p2".into()],
        now_ms: 35_000,
    });
    assert_eq!(
        deliv_fx,
        vec![QueueEffect::UndoDeliveredNotice {
            prompt_id: "p2".into(),
        }]
    );
    assert!(q.items().is_empty());

    // Test GONE_SECS = 30 absence grace and MUTATION_TIMEOUT_SECS = 60.
    let fx3 = q.step(QueueEvent::Enqueue {
        prompt: make_prompt("p3", "ghost", Delivery::Queue),
        now_ms: 40_000,
    });
    let a3 = match fx3[0] {
        QueueEffect::SendMutation { attempt, .. } => attempt,
        _ => unreachable!(),
    };
    // Mutation times out at 40_000 + 60_000 = 100_000.
    assert!(q.step(QueueEvent::Tick { now_ms: 99_999 }).is_empty());
    let to_fx = q.step(QueueEvent::Tick { now_ms: 100_000 });
    assert!(matches!(
        to_fx[0],
        QueueEffect::MutationTimedOut { attempt, .. } if attempt == a3
    ));
    // Late success after timeout is rejected as stale.
    assert_eq!(
        q.step(QueueEvent::MutationSucceeded { attempt: a3 }),
        vec![QueueEffect::StaleAttemptIgnored { attempt: a3 }]
    );

    // GONE_SECS = 30 grace: missing at 110_000, still kept at 139_999, pruned at 140_000.
    q.step(QueueEvent::Synced {
        server_ids: vec![],
        delivered_ids: vec![],
        now_ms: 110_000,
    });
    assert_eq!(q.items().len(), 1);
    q.step(QueueEvent::Synced {
        server_ids: vec![],
        delivered_ids: vec![],
        now_ms: 139_999,
    });
    assert_eq!(q.items().len(), 1);
    q.step(QueueEvent::Synced {
        server_ids: vec![],
        delivered_ids: vec![],
        now_ms: 140_000,
    });
    assert!(q.items().is_empty());
}

#[test]
fn session_run_state_priority_and_stopping_freeze() {
    let ordered = [
        LiveActivity::Working,
        LiveActivity::WaitingSubagents { count: 2 },
        LiveActivity::WaitingScript { count: 1 },
        LiveActivity::WaitingShell { count: 1 },
        LiveActivity::Thinking,
        LiveActivity::Retrying {
            attempt: 1,
            retry_at_ms: 5_000,
            message: "429".into(),
        },
        LiveActivity::WaitingUser,
        LiveActivity::Preparing,
    ];
    for pair in ordered.windows(2) {
        assert!(pair[0].rank() < pair[1].rank());
        assert!(pair[0] < pair[1]);
    }

    // Retrying ALWAYS beats Thinking.
    let signals = RunSignals {
        thinking: true,
        retry: Some(RetryInfo {
            attempt: 2,
            retry_at_ms: 9_000,
            message: "rate limited".into(),
        }),
        active_shells: 1,
        ..Default::default()
    };
    assert!(matches!(
        derive_live_activity(&signals),
        LiveActivity::Retrying { attempt: 2, .. }
    ));

    // WaitingUser beats Retrying, Preparing beats WaitingUser.
    let mut s_wait = signals.clone();
    s_wait.waiting_user = true;
    assert_eq!(derive_live_activity(&s_wait), LiveActivity::WaitingUser);
    s_wait.preparing = true;
    assert_eq!(derive_live_activity(&s_wait), LiveActivity::Preparing);

    // Stopping freeze: late server activity MUST NOT resurrect Running.
    let mut run_state = SessionRunState::Idle;
    assert!(run_state.transition(RunEvent::TurnStarted {
        signals: RunSignals {
            active_shells: 1,
            ..Default::default()
        }
    }));
    assert!(run_state.can_background());
    assert!(run_state.transition(RunEvent::StopRequested { now_ms: 5_000 }));
    assert!(run_state.is_stopping());
    assert!(!run_state.can_background());

    assert!(!run_state.transition(RunEvent::ActivityUpdated { signals: s_wait }));
    assert!(!run_state.transition(RunEvent::TurnStarted {
        signals: RunSignals {
            thinking: true,
            ..Default::default()
        }
    }));
    assert_eq!(run_state, SessionRunState::Stopping { since_ms: 5_000 });

    assert!(run_state.transition(RunEvent::TurnFinished {
        interrupted: true,
        now_ms: 5_400,
    }));
    assert_eq!(run_state, SessionRunState::Interrupted { at_ms: 5_400 });
    assert!(run_state.transition(RunEvent::Reset));
    assert_eq!(run_state, SessionRunState::Idle);
}

#[test]
fn follow_machine_jump_to_latest_and_anchoring() {
    let mut f = FollowMachine::new();
    assert!(f.is_following());
    assert!(!f.show_jump_to_latest());
    assert_eq!(
        f.step(FollowEvent::ContentAppended {
            screens_from_bottom: 0.0
        }),
        FollowEffect::ScrollToBottom
    );

    // Detach slightly (< 1.0 screens): pill stays hidden.
    f.step(FollowEvent::UserScrolled {
        at_bottom: false,
        screens_from_bottom: 0.6,
    });
    assert_eq!(f.state(), &FollowState::Detached { far: false });
    assert!(!f.show_jump_to_latest());

    // Scroll far (> 1.0 screens): pill appears.
    f.step(FollowEvent::UserScrolled {
        at_bottom: false,
        screens_from_bottom: 1.4,
    });
    assert_eq!(f.state(), &FollowState::Detached { far: true });
    assert!(f.show_jump_to_latest());

    // Disclosure toggled above the fold -> Anchored + KeepAnchorOnScreen.
    let eff = f.step(FollowEvent::DisclosureToggled {
        key: "tool-42".into(),
        at_bottom: false,
        screens_from_bottom: 1.2,
    });
    assert_eq!(eff, FollowEffect::KeepAnchorOnScreen("tool-42".into()));
    assert_eq!(
        f.state(),
        &FollowState::Anchored {
            key: "tool-42".into(),
            far: true
        }
    );
    assert!(f.show_jump_to_latest());

    // Viewport resize preserves or updates anchor.
    assert_eq!(
        f.step(FollowEvent::ViewportResized { preserve_key: None }),
        FollowEffect::KeepAnchorOnScreen("tool-42".into())
    );

    // JumpToLatest re-attaches and hides pill.
    assert_eq!(
        f.step(FollowEvent::JumpToLatest),
        FollowEffect::ScrollToBottom
    );
    assert!(f.is_following());
    assert!(!f.show_jump_to_latest());
}

#[test]
fn free_limit_machine_clamps_hydrates_and_has_zero_idle_wakes() {
    assert_eq!(MAX_RETRY_AFTER_MS, 45 * 24 * 60 * 60 * 1000);
    assert_eq!(FALLBACK_RETRY_AFTER_MS, 60 * 60 * 1000);

    let mut m = FreeLimitMachine::new();
    assert_eq!(m.next_wake_at_ms(), None);

    // None / 0 -> 1h fallback.
    let fx = m.step(FreeLimitEvent::HitFreeLimit {
        now_ms: 10_000,
        retry_after_ms: None,
        reason: Some("daily cap".into()),
    });
    let expected = 10_000 + FALLBACK_RETRY_AFTER_MS;
    assert_eq!(m.next_wake_at_ms(), Some(expected));
    assert_eq!(
        fx,
        vec![
            FreeLimitEffect::PersistExpiry(Some(expected)),
            FreeLimitEffect::ScheduleWake(expected),
        ]
    );

    // Oversized retry_after_ms clamped to 45d.
    m.step(FreeLimitEvent::HitFreeLimit {
        now_ms: 1_000,
        retry_after_ms: Some(MAX_RETRY_AFTER_MS * 3),
        reason: None,
    });
    assert_eq!(m.next_wake_at_ms(), Some(1_000 + MAX_RETRY_AFTER_MS));

    // PaidProviderConnected auto-clears and cancels wake.
    let clear_fx = m.step(FreeLimitEvent::PaidProviderConnected);
    assert_eq!(m.state(), &FreeLimitState::Clear);
    assert_eq!(m.next_wake_at_ms(), None);
    assert_eq!(
        clear_fx,
        vec![
            FreeLimitEffect::PersistExpiry(None),
            FreeLimitEffect::CancelWake,
        ]
    );

    // Hydrate from persisted timestamp & expire on Tick.
    m.step(FreeLimitEvent::Hydrate {
        persisted_expires_at_ms: 50_000,
        now_ms: 20_000,
        reason: None,
    });
    assert_eq!(m.next_wake_at_ms(), Some(50_000));
    assert_eq!(m.remaining_ms(20_000), Some(30_000));
    assert!(m.step(FreeLimitEvent::Tick { now_ms: 49_999 }).is_empty());
    let exp_fx = m.step(FreeLimitEvent::Tick { now_ms: 50_000 });
    assert_eq!(m.state(), &FreeLimitState::Clear);
    assert_eq!(m.next_wake_at_ms(), None);
    assert_eq!(exp_fx.len(), 2);
}

#[test]
fn connect_machine_backdrop_guard_orphan_cancel_and_paste_error() {
    let mut c = ConnectMachine::new();
    assert!(!c.authorizing());
    c.step(ConnectEvent::CatalogLoaded);
    assert_eq!(c.state(), &ConnectState::Choosing);

    // Backdrop click closes modal when not authorizing.
    assert_eq!(
        c.step(ConnectEvent::BackdropClicked),
        vec![ConnectEffect::CloseModal]
    );

    // Select method with form -> Form -> SubmitForm -> Starting.
    c.step(ConnectEvent::SelectMethod {
        provider_id: "github-copilot".into(),
        method_id: "device".into(),
        requires_form: true,
    });
    assert!(matches!(c.state(), ConnectState::Form { .. }));
    let start_fx = c.step(ConnectEvent::SubmitForm {
        values: BTreeMap::from([("deployment".into(), "github.com".into())]),
    });
    let a1 = match &start_fx[0] {
        ConnectEffect::BeginConnect { attempt, .. } => *attempt,
        other => panic!("expected BeginConnect, got {other:?}"),
    };
    assert!(c.authorizing());
    // Backdrop click blocked during Starting!
    assert!(c.step(ConnectEvent::BackdropClicked).is_empty());

    // User clicks Back while Starting -> invalidates a1; late OauthStarted cancels orphan!
    c.step(ConnectEvent::NavigateBack);
    assert_eq!(c.state(), &ConnectState::Choosing);
    let orphan_fx = c.step(ConnectEvent::OauthStarted {
        attempt: a1,
        provider_id: "github-copilot".into(),
        attempt_id: "att-orphan".into(),
        url: "https://github.com/login/device".into(),
        user_code: Some("ABCD-1234".into()),
        paste_supported: false,
        is_remote: false,
    });
    assert_eq!(
        orphan_fx,
        vec![ConnectEffect::CancelOrphanAttempt {
            provider_id: "github-copilot".into(),
            attempt_id: "att-orphan".into(),
        }]
    );

    // Start fresh remote OAuth flow -> Waiting -> paste error keeps Waiting intact!
    let start2 = c.step(ConnectEvent::SelectMethod {
        provider_id: "openai".into(),
        method_id: "chatgpt-token-sharing".into(),
        requires_form: false,
    });
    let a2 = match &start2[0] {
        ConnectEffect::BeginConnect { attempt, .. } => *attempt,
        _ => unreachable!(),
    };
    let open_fx = c.step(ConnectEvent::OauthStarted {
        attempt: a2,
        provider_id: "openai".into(),
        attempt_id: "att-live".into(),
        url: "https://auth.openai.com/authorize".into(),
        user_code: None,
        paste_supported: true,
        is_remote: true,
    });
    assert_eq!(
        open_fx,
        vec![ConnectEffect::OpenBrowserUrl(
            "https://auth.openai.com/authorize".into()
        )]
    );
    assert!(c.authorizing());
    assert!(c.should_auto_expand_paste());
    assert!(c.step(ConnectEvent::BackdropClicked).is_empty());

    let err_fx = c.step(ConnectEvent::PasteRedirectRejected {
        attempt: a2,
        message: "OAuth state mismatch".into(),
    });
    assert_eq!(
        err_fx,
        vec![ConnectEffect::ShowPasteError("OAuth state mismatch".into())]
    );
    assert_eq!(c.paste_error(), Some("OAuth state mismatch"));
    assert!(matches!(c.state(), ConnectState::Waiting { attempt_id, .. } if attempt_id == "att-live"));

    c.step(ConnectEvent::AttemptCompleted {
        attempt: a2,
        provider_id: "openai".into(),
        credential_id: "cred-99".into(),
    });
    assert_eq!(
        c.state(),
        &ConnectState::Connected {
            provider_id: "openai".into(),
            credential_id: "cred-99".into(),
        }
    );
    assert!(!c.authorizing());
}

#[test]
fn memory_sweep_machine_periodic_active_and_zero_rested_wakes() {
    assert_eq!(SWEEP_INTERVAL_SECS, 30);
    let mut s = MemorySweepMachine::new();
    assert_eq!(s.state(), &MemorySweepState::Rested);
    assert_eq!(s.next_wake_at_ms(), None);

    assert_eq!(
        s.step(MemorySweepEvent::ActivityStarted { now_ms: 1_000 }),
        MemorySweepEffect::None
    );
    assert_eq!(s.next_wake_at_ms(), Some(31_000));

    // Repeated ActivityStarted does NOT postpone the scheduled 30s sweep.
    s.step(MemorySweepEvent::ActivityStarted { now_ms: 20_000 });
    assert_eq!(s.next_wake_at_ms(), Some(31_000));

    assert_eq!(
        s.step(MemorySweepEvent::Tick { now_ms: 30_999 }),
        MemorySweepEffect::None
    );
    assert_eq!(
        s.step(MemorySweepEvent::Tick { now_ms: 31_000 }),
        MemorySweepEffect::ReclaimQuiet
    );
    assert_eq!(s.next_wake_at_ms(), Some(61_000));

    // Stopping activity runs one optional settle reclaim and clears wake timer!
    assert_eq!(
        s.step(MemorySweepEvent::ActivityStopped {
            settle_reclaim: true
        }),
        MemorySweepEffect::ReclaimQuiet
    );
    assert_eq!(s.state(), &MemorySweepState::Rested);
    assert_eq!(s.next_wake_at_ms(), None);
}

#[test]
fn queue_cancel_edit_while_mutating_and_connect_command_orphan_and_refresh() {
    // Verify crate-root flat re-exports work cleanly alongside module paths.
    let mut q = opencode_core::QueueMachine::new();
    let fx = q.step(opencode_core::QueueEvent::Enqueue {
        prompt: make_prompt("p1", "initial", opencode_core::Delivery::Queue),
        now_ms: 100,
    });
    let a1 = match fx[0] {
        QueueEffect::SendMutation { attempt, .. } => attempt,
        _ => unreachable!(),
    };
    q.step(QueueEvent::BeginEdit {
        prompt_id: "p1".into(),
        composer_draft: Some("stashed".into()),
    });
    assert!(matches!(q.state(), QueueState::EditingWhileMutating { .. }));
    let cancel_fx = q.step(QueueEvent::CancelEdit);
    assert_eq!(
        cancel_fx,
        vec![QueueEffect::RestoreComposerDraft("stashed".into())]
    );
    assert!(matches!(q.state(), QueueState::Mutating { attempt, .. } if *attempt == a1));

    // CommandStarted with stale attempt emits CancelOrphanAttempt; RequestClose while Waiting cancels.
    let mut c = opencode_core::ConnectMachine::new();
    c.step(ConnectEvent::CatalogLoaded);
    let s1 = c.step(ConnectEvent::SelectMethod {
        provider_id: "org-wellknown".into(),
        method_id: "command".into(),
        requires_form: false,
    });
    let a_cmd = match s1[0] {
        ConnectEffect::BeginConnect { attempt, .. } => attempt,
        _ => unreachable!(),
    };
    c.step(ConnectEvent::NavigateBack);
    let orphan = c.step(ConnectEvent::CommandStarted {
        attempt: a_cmd,
        provider_id: "org-wellknown".into(),
        attempt_id: "cmd-orphan-1".into(),
        status_message: "Authenticating...".into(),
    });
    assert_eq!(
        orphan,
        vec![ConnectEffect::CancelOrphanAttempt {
            provider_id: "org-wellknown".into(),
            attempt_id: "cmd-orphan-1".into(),
        }]
    );

    // Refresh attempt fencing.
    let r_fx = c.step(ConnectEvent::StartRefresh {
        provider_id: "openai".into(),
    });
    let a_ref = match r_fx[0] {
        ConnectEffect::BeginRefresh { attempt, .. } => attempt,
        _ => unreachable!(),
    };
    assert!(c.authorizing());
    assert_eq!(
        c.step(ConnectEvent::RefreshCompleted {
            attempt: a_cmd,
            provider_id: "openai".into(),
            credential_id: "stale".into(),
        }),
        vec![ConnectEffect::StaleAttemptIgnored { attempt: a_cmd }]
    );
    c.step(ConnectEvent::RefreshCompleted {
        attempt: a_ref,
        provider_id: "openai".into(),
        credential_id: "cred-fresh".into(),
    });
    assert_eq!(
        c.state(),
        &ConnectState::Connected {
            provider_id: "openai".into(),
            credential_id: "cred-fresh".into(),
        }
    );
}

