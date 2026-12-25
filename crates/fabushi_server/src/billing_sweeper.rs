use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::db::billing_store::BillingSubscriptionSweepOutcome;
use crate::routes::billing::broadcast_billing_update;
use crate::server::AppState;

/// Stale usage reservation expiry cadence (60 seconds).
pub const RESERVATION_SWEEP_INTERVAL_SECS: u64 = 60;
/// Due subscription renewal / period-end downgrade cadence (15 minutes).
pub const SUBSCRIPTION_SWEEP_INTERVAL_SECS: u64 = 15 * 60;

/// Deterministic report returned by [`run_billing_sweep_once`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BillingSweepReport {
    pub expired_reservations: usize,
    pub subscriptions: BillingSubscriptionSweepOutcome,
}

/// Runs one full sweep cycle (expired reservations + due subscriptions + WS notifications)
/// deterministically at `now_ms`. Used both by the background daemon and E2E tests.
pub async fn run_billing_sweep_once(state: &AppState, now_ms: i64) -> BillingSweepReport {
    let expired_reservations = match state.db.billing_expire_all_stale_reservations(now_ms) {
        Ok(n) => n,
        Err(err) => {
            tracing::warn!(
                phase = "billing_sweeper_reservations",
                error = %err,
                "BillingSweeper failed expiring stale usage reservations"
            );
            0
        }
    };

    let subscriptions = run_subscription_sweep_once(state, now_ms);

    BillingSweepReport {
        expired_reservations,
        subscriptions,
    }
}

fn run_subscription_sweep_once(state: &AppState, now_ms: i64) -> BillingSubscriptionSweepOutcome {
    match state.db.billing_sweep_due_subscriptions(now_ms) {
        Ok(outcome) => {
            for ws_id in &outcome.renewed_workspaces {
                broadcast_billing_update(state, ws_id, "subscription_renewed", None, None);
            }
            for ws_id in &outcome.grace_retry_workspaces {
                broadcast_billing_update(state, ws_id, "subscription_grace_retry", None, None);
            }
            for ws_id in &outcome.expired_workspaces {
                broadcast_billing_update(state, ws_id, "subscription_expired", None, None);
            }
            for ws_id in &outcome.downgraded_canceled_workspaces {
                broadcast_billing_update(state, ws_id, "subscription_downgraded", None, None);
            }
            outcome
        }
        Err(err) => {
            tracing::warn!(
                phase = "billing_sweeper_subscriptions",
                error = %err,
                "BillingSweeper failed sweeping due subscriptions"
            );
            BillingSubscriptionSweepOutcome::default()
        }
    }
}

/// Spawns the lightweight background `BillingSweeper` tokio task ONCE per [`AppState`].
///
/// Holds only a `Weak<AppState>` and listens on `gateway_hub.subscribe_shutdown()` so the task
/// terminates immediately when the server shuts down or a test `AppState` is dropped.
pub fn spawn_billing_sweeper(state: &Arc<AppState>) {
    if state
        .billing_sweeper_started
        .swap(true, Ordering::AcqRel)
    {
        return;
    }
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        state.billing_sweeper_started.store(false, Ordering::Release);
        return;
    };

    let weak_state = Arc::downgrade(state);
    let mut shutdown_rx = state.gateway_hub.subscribe_shutdown();
    rt.spawn(async move {
        let mut res_ticker =
            tokio::time::interval(Duration::from_secs(RESERVATION_SWEEP_INTERVAL_SECS));
        res_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        res_ticker.tick().await;

        let mut sub_ticker =
            tokio::time::interval(Duration::from_secs(SUBSCRIPTION_SWEEP_INTERVAL_SECS));
        sub_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        sub_ticker.tick().await;

        loop {
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = res_ticker.tick() => {
                    let Some(st) = weak_state.upgrade() else {
                        break;
                    };
                    if st.gateway_hub.is_shutdown() {
                        break;
                    }
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    if let Err(err) = st.db.billing_expire_all_stale_reservations(now_ms) {
                        tracing::warn!(
                            phase = "billing_sweeper_reservations",
                            error = %err,
                            "BillingSweeper reservation sweep failed"
                        );
                    }
                    drop(st);
                }
                _ = sub_ticker.tick() => {
                    let Some(st) = weak_state.upgrade() else {
                        break;
                    };
                    if st.gateway_hub.is_shutdown() {
                        break;
                    }
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let _ = run_subscription_sweep_once(&st, now_ms);
                    drop(st);
                }
            }
        }
    });
}
