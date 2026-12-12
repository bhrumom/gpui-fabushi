//! `space.*` and `page.close` RPC handlers for [`super::BrowserCodeRunner`].

use std::collections::{HashMap, HashSet};

use parking_lot::Mutex;
use serde_json::{Value, json};

use super::dispatch::{
    DispatchHost, RoundSharedState, RpcDispatchReply, map_error_to_reply, record_touched_space,
};
use super::{CodeRunnerTabSummary, CodeRunnerTaskSpaceInfo};
use crate::browser_run::{
    ActionReceipt, BrowserRunGuard, BrowserRunStep, BrowserRunStepAction,
    BrowserRunStepErrorPolicy, GuardDecision,
};
use crate::page_ledger::PageOrigin;
use crate::round_status::{RoundSpaceState, RoundSpaceStatus, RoundStatusPage};
use crate::types::BotBrowserError;

pub(crate) async fn dispatch_space_method(
    host: &DispatchHost<'_>,
    guard: &dyn BrowserRunGuard,
    shared: &Mutex<RoundSharedState>,
    step_index: usize,
    method: &str,
    params: &Value,
) -> RpcDispatchReply {
    match method {
        "space.list" => match host_list_spaces(host).await {
            Ok(list) => RpcDispatchReply::Ok(serde_json::to_value(list).unwrap_or(Value::Null)),
            Err(err) => RpcDispatchReply::err("SPACE_ERROR", err.to_string(), false),
        },
        "space.create" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let profile_id = params
                .get("opts")
                .and_then(|o| o.get("profileId").or_else(|| o.get("profile_id")))
                .and_then(Value::as_str);
            match host_create_space(host, name, profile_id).await {
                Ok(info) => {
                    record_touched_space(shared, &info, false);
                    RpcDispatchReply::Ok(serde_json::to_value(info).unwrap_or(Value::Null))
                }
                Err(err) => RpcDispatchReply::err("SPACE_CREATE_ERROR", err.to_string(), false),
            }
        }
        "space.use" => {
            let key = params.get("nameOrId").unwrap_or(&Value::Null);
            match host_use_space(host, key).await {
                Ok(info) => {
                    record_touched_space(shared, &info, false);
                    RpcDispatchReply::Ok(serde_json::to_value(info).unwrap_or(Value::Null))
                }
                Err(err) => map_error_to_reply(&err, shared, step_index, method),
            }
        }
        "space.claim" => {
            let key = params.get("nameOrId").unwrap_or(&Value::Null);
            match host_claim_space(host, key).await {
                Ok(info) => {
                    record_touched_space(shared, &info, true);
                    RpcDispatchReply::Ok(serde_json::to_value(info).unwrap_or(Value::Null))
                }
                Err(err) => map_error_to_reply(&err, shared, step_index, method),
            }
        }
        "space.takeOver" => {
            let key = params.get("nameOrId").unwrap_or(&Value::Null);
            match host_take_over_space(host, key).await {
                Ok(info) => {
                    record_touched_space(shared, &info, true);
                    RpcDispatchReply::Ok(serde_json::to_value(info).unwrap_or(Value::Null))
                }
                Err(err) => map_error_to_reply(&err, shared, step_index, method),
            }
        }
        "space.pages" | "space.tabs" => {
            let space_id = params.get("spaceId").and_then(Value::as_u64).unwrap_or(1);
            match host_list_pages(host, space_id).await {
                Ok(tabs) => RpcDispatchReply::Ok(serde_json::to_value(tabs).unwrap_or(Value::Null)),
                Err(err) => RpcDispatchReply::err("SPACE_PAGES_ERROR", err.to_string(), false),
            }
        }
        "space.newPage" => {
            let space_id = params.get("spaceId").and_then(Value::as_u64).unwrap_or(1);
            let url = params
                .get("opts")
                .and_then(|o| o.get("url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let synthetic_step = BrowserRunStep {
                action: BrowserRunStepAction::NewTab {
                    url: url.map(ToString::to_string),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            };
            match guard.before_step(step_index, &synthetic_step, false).await {
                Ok(GuardDecision::Allow) => {}
                Ok(GuardDecision::HardStop(hs)) => {
                    let code = hs.code.clone();
                    let guidance = hs.guidance.clone();
                    shared.lock().mark_hard_stop(hs);
                    return RpcDispatchReply::err(code, guidance, true);
                }
                Err(err) => return map_error_to_reply(&err, shared, step_index, method),
            }
            let started = std::time::Instant::now();
            match host_new_page(host, space_id, url).await {
                Ok(tab) => {
                    if url.is_some() {
                        let receipt = ActionReceipt {
                            step_index,
                            action: method.to_string(),
                            ok: true,
                            duration_ms: started.elapsed().as_millis() as u64,
                            url: (!tab.url.trim().is_empty()).then(|| tab.url.clone()),
                            detail: Some(format!("opened {}", tab.label)),
                            saved_var: None,
                            value: None,
                            popups: Vec::new(),
                            dialog: None,
                            transient_events: Vec::new(),
                        };
                        match guard
                            .after_step(step_index, &synthetic_step, true, false, &receipt)
                            .await
                        {
                            Ok(GuardDecision::Allow) => {}
                            Ok(GuardDecision::HardStop(hs)) => {
                                let code = hs.code.clone();
                                let guidance = hs.guidance.clone();
                                shared.lock().mark_hard_stop(hs);
                                return RpcDispatchReply::err(code, guidance, true);
                            }
                            Err(err) => {
                                return map_error_to_reply(&err, shared, step_index, method);
                            }
                        }
                    }
                    shared.lock().tracker.add_page(
                        space_id,
                        RoundStatusPage {
                            label: tab.label.clone(),
                            title: tab.title.clone(),
                            target_id: tab.target_id.clone(),
                            opened_by: tab.opened_by,
                            created_in_task: true,
                        },
                    );
                    RpcDispatchReply::Ok(serde_json::to_value(tab).unwrap_or(Value::Null))
                }
                Err(err) => map_error_to_reply(&err, shared, step_index, method),
            }
        }
        "space.handOff" => {
            let space_id = params.get("spaceId").and_then(Value::as_u64).unwrap_or(1);
            match host_hand_off(host, space_id).await {
                Ok(info) => {
                    let mut st = shared.lock();
                    st.tracker.touch_space(info.space_id, &info.name);
                    st.tracker.clear_space_notices(info.space_id);
                    st.tracker.record_space_status(
                        info.space_id,
                        RoundSpaceStatus {
                            state: RoundSpaceState::UserControl,
                            pages: None,
                            created_by_user: info.created_by_user,
                        },
                    );
                    RpcDispatchReply::Ok(serde_json::to_value(info).unwrap_or(Value::Null))
                }
                Err(err) => RpcDispatchReply::err("SPACE_HANDOFF_ERROR", err.to_string(), false),
            }
        }
        "space.finish" => {
            let space_id = params.get("spaceId").and_then(Value::as_u64).unwrap_or(1);
            let keep = params.get("keep").unwrap_or(&Value::Null);
            match host_finish(host, space_id, keep).await {
                Ok(info) => {
                    let mut st = shared.lock();
                    st.tracker.touch_space(info.space_id, &info.name);
                    st.tracker.clear_space_notices(info.space_id);
                    st.tracker.record_space_status(
                        info.space_id,
                        RoundSpaceStatus {
                            state: info.state,
                            pages: (info.state == RoundSpaceState::Finished)
                                .then(|| info.pages.clone()),
                            created_by_user: info.created_by_user,
                        },
                    );
                    RpcDispatchReply::Ok(serde_json::to_value(info).unwrap_or(Value::Null))
                }
                Err(err) => RpcDispatchReply::err("SPACE_FINISH_ERROR", err.to_string(), false),
            }
        }
        other => RpcDispatchReply::err(
            "UNKNOWN_METHOD",
            format!("Unsupported space RPC method '{other}'"),
            false,
        ),
    }
}

pub(crate) async fn dispatch_close_page(
    host: &DispatchHost<'_>,
    shared: &Mutex<RoundSharedState>,
    space_id: u64,
    label: &str,
) -> RpcDispatchReply {
    let res = match host {
        DispatchHost::Owned(h) => h.close_page(space_id, label).await,
        DispatchHost::Borrowed { spaces, .. } => {
            let mut st = spaces.lock();
            if let Some(sp) = st.spaces.get_mut(&space_id) {
                let before = sp.pages.len();
                sp.pages.retain(|p| p.label != label);
                if sp.pages.len() == before {
                    Err(BotBrowserError::ScriptReplay(format!(
                        "page '{label}' not found in space {space_id}"
                    )))
                } else {
                    Ok(())
                }
            } else {
                Err(BotBrowserError::ScriptReplay(format!(
                    "unknown space {space_id}"
                )))
            }
        }
    };
    match res {
        Ok(()) => {
            shared.lock().tracker.remove_page(space_id, label);
            RpcDispatchReply::Ok(json!({ "closed": true, "label": label }))
        }
        Err(err) => RpcDispatchReply::err("CLOSE_PAGE_ERROR", err.to_string(), false),
    }
}

async fn host_list_spaces(
    host: &DispatchHost<'_>,
) -> Result<Vec<CodeRunnerTaskSpaceInfo>, BotBrowserError> {
    match host {
        DispatchHost::Owned(h) => h.list_task_spaces().await,
        DispatchHost::Borrowed {
            backend, spaces, ..
        } => {
            let title = backend.page_title().await.unwrap_or_default();
            let guard = spaces.lock();
            Ok(guard
                .spaces
                .values()
                .map(|s| {
                    let mut cloned = s.clone();
                    for p in &mut cloned.pages {
                        if p.title.is_empty() {
                            p.title = title.clone();
                        }
                    }
                    cloned
                })
                .collect())
        }
    }
}

async fn host_create_space(
    host: &DispatchHost<'_>,
    name: &str,
    profile_id: Option<&str>,
) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
    match host {
        DispatchHost::Owned(h) => h.create_task_space(name, profile_id).await,
        DispatchHost::Borrowed {
            backend, spaces, ..
        } => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Err(BotBrowserError::ScriptValidation(
                    "createTaskSpace requires a non-empty name".to_string(),
                ));
            }
            let title = backend.page_title().await.unwrap_or_default();
            let mut st = spaces.lock();
            if st
                .spaces
                .values()
                .any(|s| s.name.eq_ignore_ascii_case(trimmed) && s.state != RoundSpaceState::Closed)
            {
                return Err(BotBrowserError::ScriptValidation(format!(
                    "task space '{trimmed}' already exists"
                )));
            }
            let space_id = st.next_space_id;
            st.next_space_id += 1;
            let info = CodeRunnerTaskSpaceInfo {
                space_id,
                name: trimmed.to_string(),
                ownership: "agent".to_string(),
                state: RoundSpaceState::Ready,
                created_by_user: false,
                pages: vec![RoundStatusPage {
                    label: "p1".to_string(),
                    title,
                    target_id: format!("t{space_id}_1"),
                    opened_by: PageOrigin::Agent,
                    created_in_task: true,
                }],
            };
            st.spaces.insert(space_id, info.clone());
            st.next_page_nums.insert(space_id, 2);
            Ok(info)
        }
    }
}

async fn host_use_space(
    host: &DispatchHost<'_>,
    key: &Value,
) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
    match host {
        DispatchHost::Owned(h) => h.use_task_space(key).await,
        DispatchHost::Borrowed { spaces, .. } => {
            let st = spaces.lock();
            let id = find_borrowed_space(&st.spaces, key).ok_or_else(|| {
                BotBrowserError::ScriptReplay(format!("task space not found: {key}"))
            })?;
            let info = &st.spaces[&id];
            if info.state != RoundSpaceState::Ready {
                return Err(BotBrowserError::ControlCancelled(format!(
                    "task space '{}' ({id}) is '{}' and must be claimed or taken over first",
                    info.name,
                    info.state.as_str()
                )));
            }
            Ok(info.clone())
        }
    }
}

async fn host_claim_space(
    host: &DispatchHost<'_>,
    key: &Value,
) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
    match host {
        DispatchHost::Owned(h) => h.claim_task_space(key).await,
        DispatchHost::Borrowed { spaces, .. } => {
            let mut st = spaces.lock();
            let id = find_borrowed_space(&st.spaces, key).ok_or_else(|| {
                BotBrowserError::ScriptReplay(format!("task space not found: {key}"))
            })?;
            let info = st.spaces.get_mut(&id).expect("exists");
            info.ownership = "agent".to_string();
            info.state = RoundSpaceState::Ready;
            Ok(info.clone())
        }
    }
}

async fn host_take_over_space(
    host: &DispatchHost<'_>,
    key: &Value,
) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
    match host {
        DispatchHost::Owned(h) => h.take_over_task_space(key).await,
        DispatchHost::Borrowed { .. } => host_claim_space(host, key).await,
    }
}

async fn host_list_pages(
    host: &DispatchHost<'_>,
    space_id: u64,
) -> Result<Vec<CodeRunnerTabSummary>, BotBrowserError> {
    match host {
        DispatchHost::Owned(h) => h.list_pages(space_id).await,
        DispatchHost::Borrowed {
            backend, spaces, ..
        } => {
            let url = backend.current_url().await.unwrap_or_default();
            let title = backend.page_title().await.unwrap_or_default();
            let st = spaces.lock();
            let info = st.spaces.get(&space_id).ok_or_else(|| {
                BotBrowserError::ScriptReplay(format!("unknown space {space_id}"))
            })?;
            Ok(info
                .pages
                .iter()
                .enumerate()
                .map(|(i, p)| CodeRunnerTabSummary {
                    label: p.label.clone(),
                    title: if p.title.is_empty() {
                        title.clone()
                    } else {
                        p.title.clone()
                    },
                    target_id: p.target_id.clone(),
                    opened_by: p.opened_by,
                    url: url.clone(),
                    active: i == 0,
                    created_in_task: p.created_in_task,
                })
                .collect())
        }
    }
}

async fn host_new_page(
    host: &DispatchHost<'_>,
    space_id: u64,
    url: Option<&str>,
) -> Result<CodeRunnerTabSummary, BotBrowserError> {
    match host {
        DispatchHost::Owned(h) => h.new_page(space_id, url).await,
        DispatchHost::Borrowed {
            backend, spaces, ..
        } => {
            if let Some(u) = url.filter(|u| !u.trim().is_empty()) {
                let _ = backend.navigate(u).await?;
            }
            let cur_url = backend.current_url().await.unwrap_or_default();
            let title = backend.page_title().await.unwrap_or_default();
            let mut st = spaces.lock();
            let next_n = *st.next_page_nums.get(&space_id).unwrap_or(&2);
            st.next_page_nums.insert(space_id, next_n + 1);
            let info = st.spaces.get_mut(&space_id).ok_or_else(|| {
                BotBrowserError::ScriptReplay(format!("unknown space {space_id}"))
            })?;
            let page = RoundStatusPage {
                label: format!("p{next_n}"),
                title: title.clone(),
                target_id: format!("t{space_id}_{next_n}"),
                opened_by: PageOrigin::Agent,
                created_in_task: true,
            };
            info.pages.push(page.clone());
            Ok(CodeRunnerTabSummary {
                label: page.label,
                title,
                target_id: page.target_id,
                opened_by: PageOrigin::Agent,
                url: cur_url,
                active: true,
                created_in_task: true,
            })
        }
    }
}

async fn host_hand_off(
    host: &DispatchHost<'_>,
    space_id: u64,
) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
    match host {
        DispatchHost::Owned(h) => h.hand_off_space(space_id).await,
        DispatchHost::Borrowed { spaces, .. } => {
            let mut st = spaces.lock();
            let info = st.spaces.get_mut(&space_id).ok_or_else(|| {
                BotBrowserError::ScriptReplay(format!("unknown space {space_id}"))
            })?;
            info.ownership = "user".to_string();
            info.state = RoundSpaceState::UserControl;
            Ok(info.clone())
        }
    }
}

async fn host_finish(
    host: &DispatchHost<'_>,
    space_id: u64,
    keep: &Value,
) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
    match host {
        DispatchHost::Owned(h) => h.finish_space(space_id, keep).await,
        DispatchHost::Borrowed { spaces, .. } => {
            let keep_all = keep.as_str().is_some_and(|s| s.eq_ignore_ascii_case("all"));
            let keep_set: HashSet<String> = keep
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let mut st = spaces.lock();
            let info = st.spaces.get_mut(&space_id).ok_or_else(|| {
                BotBrowserError::ScriptReplay(format!("unknown space {space_id}"))
            })?;
            if !keep_all {
                info.pages
                    .retain(|p| p.opened_by != PageOrigin::Agent || keep_set.contains(&p.label));
            }
            if info.pages.is_empty() {
                info.state = RoundSpaceState::Closed;
                info.ownership = "closed".to_string();
            } else {
                info.state = RoundSpaceState::Finished;
                info.ownership = "user".to_string();
            }
            Ok(info.clone())
        }
    }
}

fn find_borrowed_space(
    spaces: &HashMap<u64, CodeRunnerTaskSpaceInfo>,
    key: &Value,
) -> Option<u64> {
    if let Some(id) = key.as_u64() {
        return spaces.contains_key(&id).then_some(id);
    }
    if let Some(s) = key.as_str() {
        let trimmed = s.trim();
        if let Ok(id) = trimmed.parse::<u64>() {
            if spaces.contains_key(&id) {
                return Some(id);
            }
        }
        return spaces
            .values()
            .find(|sp| sp.name.eq_ignore_ascii_case(trimmed))
            .map(|sp| sp.space_id);
    }
    None
}
