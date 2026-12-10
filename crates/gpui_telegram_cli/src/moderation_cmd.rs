#![forbid(unsafe_code)]

//! Fabushi Full AI Moderation, Official Designated Models, Visibility &
//! Reporter-Quota Reporting CLI commands (`fabushi moderation <models|report|reports|audits|visibility>`).

use std::fmt::Write as _;
use std::time::Duration;

use gpui_telegram_client::net::http_client::{HttpClient, HttpClientError};
use gpui_telegram_proto::moderation_contracts::{
    ContentReportsListResponse, ContentVisibility, ModerationAuditsListResponse,
    ModerationContentDomain, OfficialModerationModelsResponse, ReportReasonCategory,
    SubmitContentReportRequest, SubmitContentReportResponse, UpdateContentVisibilityResponse,
};

use crate::app_store_commands::{render_store_outcome, validate_server_http_url};
use crate::cli_parser::{
    CliCommand, GlobalConsumeResult, GlobalOptions, ParsedCli, split_flag_eq, take_flag_val,
    try_consume_global,
};
use crate::envelope::CliOutcome;
use crate::error::CliError;
use crate::ipc_client::FabushiBackendClient;

const MODERATION_HTTP_TIMEOUT_SECS: u64 = 90;
const ALL_MODERATION_SUBS: &str = "models|report|reports|audits|visibility";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModerationCliOp {
    Models,
    Report {
        domain: ModerationContentDomain,
        target_id: String,
        reason: ReportReasonCategory,
        detail: String,
        evidence_urls: Vec<String>,
    },
    Reports {
        limit: Option<u32>,
    },
    Audits {
        limit: Option<u32>,
    },
    Visibility {
        domain: ModerationContentDomain,
        target_id: String,
        visibility: ContentVisibility,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModerationCliCommand {
    pub op: ModerationCliOp,
}

fn consume_global(
    args: &[String],
    idx: &mut usize,
    opts: &mut GlobalOptions,
    help: &mut bool,
    version: &mut bool,
) -> Result<bool, CliError> {
    match try_consume_global(args, idx, opts)? {
        GlobalConsumeResult::Consumed => {
            *idx += 1;
            Ok(true)
        }
        GlobalConsumeResult::HelpFlag => {
            *help = true;
            *idx += 1;
            Ok(true)
        }
        GlobalConsumeResult::VersionFlag => {
            *version = true;
            *idx += 1;
            Ok(true)
        }
        GlobalConsumeResult::NotGlobal => Ok(false),
    }
}

pub fn parse_moderation_args(
    args: &[String],
    mut idx: usize,
    mut opts: GlobalOptions,
    mut help: bool,
) -> Result<ParsedCli, CliError> {
    let mut version = false;
    while idx < args.len() && args[idx].starts_with('-') {
        if !consume_global(args, &mut idx, &mut opts, &mut help, &mut version)? {
            return Err(CliError::Usage(format!(
                "Unknown flag '{}' for 'moderation'. Run 'fabushi moderation --help' for usage.",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Version { envelope: false },
        });
    }
    if help {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some("moderation".into()),
            },
        });
    }
    let Some(sub) = args.get(idx).map(String::as_str) else {
        return Err(CliError::Usage(format!(
            "Subcommand 'moderation' requires <{ALL_MODERATION_SUBS}>. Run 'fabushi moderation --help' for usage."
        )));
    };
    idx += 1;

    match sub {
        "models" => parse_models(args, idx, opts, help),
        "report" => parse_report(args, idx, opts, help),
        "reports" => parse_list_mine("reports", args, idx, opts, help),
        "audits" => parse_list_mine("audits", args, idx, opts, help),
        "visibility" => parse_visibility(args, idx, opts, help),
        other => Err(CliError::UnknownCommand(format!(
            "Unknown moderation subcommand '{other}' (expected: {ALL_MODERATION_SUBS}). Run 'fabushi moderation --help' for usage."
        ))),
    }
}

fn parse_models(
    args: &[String],
    mut idx: usize,
    mut opts: GlobalOptions,
    mut help: bool,
) -> Result<ParsedCli, CliError> {
    let mut version = false;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, &mut opts, &mut help, &mut version)? {
                continue;
            }
            return Err(CliError::Usage(format!(
                "Unknown flag '{}' for 'moderation models'",
                args[idx]
            )));
        }
        return Err(CliError::Usage(format!(
            "Unexpected argument '{}' for 'moderation models'",
            args[idx]
        )));
    }
    if version {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Version { envelope: false },
        });
    }
    if help {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some("moderation".into()),
            },
        });
    }
    Ok(ParsedCli {
        options: opts,
        command: CliCommand::Moderation(ModerationCliCommand {
            op: ModerationCliOp::Models,
        }),
    })
}

fn parse_report(
    args: &[String],
    mut idx: usize,
    mut opts: GlobalOptions,
    mut help: bool,
) -> Result<ParsedCli, CliError> {
    let mut version = false;
    let mut domain_raw: Option<String> = None;
    let mut target_id: Option<String> = None;
    let mut reason_raw: Option<String> = None;
    let mut detail: Option<String> = None;
    let mut evidence_urls: Vec<String> = Vec::new();

    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, &mut opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--domain" => domain_raw = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--target-id" | "--target" | "--id" => {
                    target_id = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--reason" | "--reason-category" | "--category" => {
                    reason_raw = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--detail" | "--reason-detail" | "--description" | "--message" => {
                    detail = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--evidence-url" | "--evidence" => {
                    let raw = take_flag_val(args, &mut idx, flag, eq)?;
                    for piece in raw.split(',') {
                        let cleaned = piece.trim().to_string();
                        if !cleaned.is_empty() && !evidence_urls.iter().any(|u| u == &cleaned) {
                            evidence_urls.push(cleaned);
                        }
                    }
                }
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'moderation report'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected positional argument '{}' for 'moderation report' (use --domain, --target-id, --reason, --detail)",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Version { envelope: false },
        });
    }
    if help {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some("moderation".into()),
            },
        });
    }

    let domain_str = domain_raw.ok_or_else(|| {
        CliError::Usage(
            "'moderation report' requires --domain <music|mini_app|game|book|product|moment|community_post|code_scene|marketplace_app|automation_app>"
                .into(),
        )
    })?;
    let domain = ModerationContentDomain::parse(&domain_str).ok_or_else(|| {
        CliError::Validation(format!(
            "Unsupported --domain '{domain_str}'. Expected one of: music, mini_app, game, book, product, moment, community_post, code_scene, marketplace_app, automation_app."
        ))
    })?;

    let target_id = target_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CliError::Usage("'moderation report' requires --target-id <ID>".into()))?;

    let reason_str = reason_raw.ok_or_else(|| {
        CliError::Usage(
            "'moderation report' requires --reason <illegal_or_harmful|nsfw_or_violence|scam_or_fraud|copyright_or_impersonation|malware_or_privacy|harassment_or_hate|spam_or_low_quality|other>"
                .into(),
        )
    })?;
    let reason = ReportReasonCategory::parse(&reason_str).ok_or_else(|| {
        CliError::Validation(format!(
            "Unsupported --reason '{reason_str}'. Expected one of: illegal_or_harmful, nsfw_or_violence, scam_or_fraud, copyright_or_impersonation, malware_or_privacy, harassment_or_hate, spam_or_low_quality, other."
        ))
    })?;

    Ok(ParsedCli {
        options: opts,
        command: CliCommand::Moderation(ModerationCliCommand {
            op: ModerationCliOp::Report {
                domain,
                target_id,
                reason,
                detail: detail.unwrap_or_default().trim().to_string(),
                evidence_urls,
            },
        }),
    })
}

fn parse_list_mine(
    sub: &str,
    args: &[String],
    mut idx: usize,
    mut opts: GlobalOptions,
    mut help: bool,
) -> Result<ParsedCli, CliError> {
    let mut version = false;
    let mut limit: Option<u32> = None;

    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, &mut opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--limit" | "-n" => {
                    let raw = take_flag_val(args, &mut idx, flag, eq)?;
                    let parsed = raw.trim().parse::<u32>().map_err(|_| {
                        CliError::Validation(format!(
                            "Invalid integer for '--limit': '{raw}' (expected positive integer)"
                        ))
                    })?;
                    if parsed == 0 {
                        return Err(CliError::Validation(
                            "'--limit' must be >= 1".to_string(),
                        ));
                    }
                    limit = Some(parsed);
                }
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'moderation {sub}'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'moderation {sub}'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Version { envelope: false },
        });
    }
    if help {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some("moderation".into()),
            },
        });
    }
    let op = if sub == "reports" {
        ModerationCliOp::Reports { limit }
    } else {
        ModerationCliOp::Audits { limit }
    };
    Ok(ParsedCli {
        options: opts,
        command: CliCommand::Moderation(ModerationCliCommand { op }),
    })
}

fn parse_visibility(
    args: &[String],
    mut idx: usize,
    mut opts: GlobalOptions,
    mut help: bool,
) -> Result<ParsedCli, CliError> {
    let mut version = false;
    let mut domain_raw: Option<String> = None;
    let mut target_id: Option<String> = None;
    let mut visibility_raw: Option<String> = None;

    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, &mut opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--domain" => domain_raw = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--target-id" | "--target" | "--id" => {
                    target_id = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--visibility" => visibility_raw = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'moderation visibility'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected positional argument '{}' for 'moderation visibility'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Version { envelope: false },
        });
    }
    if help {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some("moderation".into()),
            },
        });
    }

    let domain_str = domain_raw.ok_or_else(|| {
        CliError::Usage(
            "'moderation visibility' requires --domain <moment|product|code_scene>".into(),
        )
    })?;
    let domain = ModerationContentDomain::parse(&domain_str).ok_or_else(|| {
        CliError::Validation(format!(
            "Unsupported --domain '{domain_str}'. Expected one of: moment, product, code_scene."
        ))
    })?;
    if !matches!(
        domain,
        ModerationContentDomain::Moment
            | ModerationContentDomain::Product
            | ModerationContentDomain::CodeScene
    ) {
        return Err(CliError::Validation(format!(
            "'moderation visibility' currently supports domains: moment, product, code_scene (got '{}')",
            domain.as_str()
        )));
    }

    let target_id = target_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CliError::Usage("'moderation visibility' requires --target-id <ID>".into())
        })?;

    let vis_str = visibility_raw.ok_or_else(|| {
        CliError::Usage("'moderation visibility' requires --visibility <public|private>".into())
    })?;
    let visibility = ContentVisibility::parse(&vis_str).ok_or_else(|| {
        CliError::Validation(format!(
            "Invalid --visibility '{vis_str}' (expected: public or private)"
        ))
    })?;

    Ok(ParsedCli {
        options: opts,
        command: CliCommand::Moderation(ModerationCliCommand {
            op: ModerationCliOp::Visibility {
                domain,
                target_id,
                visibility,
            },
        }),
    })
}

fn map_moderation_http_err(err: HttpClientError) -> CliError {
    match err {
        HttpClientError::Unauthorized(msg) => CliError::Unauthorized(msg),
        HttpClientError::Conflict(msg) => CliError::Validation(msg),
        HttpClientError::Api { status: 403, message } => CliError::Forbidden(message),
        HttpClientError::Api {
            status: 400 | 402 | 404 | 422 | 429,
            message,
        } => CliError::Validation(message),
        other => CliError::Execution(other.to_string()),
    }
}

pub async fn execute_moderation_command(
    opts: &GlobalOptions,
    cmd: ModerationCliCommand,
) -> Result<CliOutcome, CliError> {
    let backend = FabushiBackendClient::from_options(opts);
    let server_url = backend.server_url().to_string();
    validate_server_http_url(&server_url)?;
    let http = HttpClient::new_with_timeout(
        server_url,
        Duration::from_secs(MODERATION_HTTP_TIMEOUT_SECS),
    );

    match cmd.op {
        ModerationCliOp::Models => {
            let resp = http
                .list_official_moderation_models(backend.token())
                .await
                .map_err(map_moderation_http_err)?;
            let data = serde_json::to_value(&resp)
                .map_err(|e| CliError::Execution(format!("encode moderation models: {e}")))?;
            render_store_outcome(opts, data, 0, None, |_| format_models_text(&resp))
        }
        ModerationCliOp::Report {
            domain,
            target_id,
            reason,
            detail,
            evidence_urls,
        } => {
            let token = backend.require_token()?.to_string();
            let req = SubmitContentReportRequest {
                domain,
                target_id,
                reason_category: reason,
                reason_detail: detail,
                evidence_urls,
            };
            let resp = http
                .submit_content_report(&token, &req)
                .await
                .map_err(map_moderation_http_err)?;
            let data = serde_json::to_value(&resp)
                .map_err(|e| CliError::Execution(format!("encode content report response: {e}")))?;
            render_store_outcome(opts, data, 0, None, |_| format_report_result_text(&resp))
        }
        ModerationCliOp::Reports { limit } => {
            let token = backend.require_token()?.to_string();
            let resp = http
                .list_my_content_reports(&token, limit)
                .await
                .map_err(map_moderation_http_err)?;
            let data = serde_json::to_value(&resp)
                .map_err(|e| CliError::Execution(format!("encode reports list: {e}")))?;
            render_store_outcome(opts, data, 0, None, |_| format_reports_table(&resp))
        }
        ModerationCliOp::Audits { limit } => {
            let token = backend.require_token()?.to_string();
            let resp = http
                .list_my_moderation_audits(&token, limit)
                .await
                .map_err(map_moderation_http_err)?;
            let data = serde_json::to_value(&resp)
                .map_err(|e| CliError::Execution(format!("encode audits list: {e}")))?;
            render_store_outcome(opts, data, 0, None, |_| format_audits_table(&resp))
        }
        ModerationCliOp::Visibility {
            domain,
            target_id,
            visibility,
        } => {
            let token = backend.require_token()?.to_string();
            let resp = match domain {
                ModerationContentDomain::Moment => {
                    http.update_moment_visibility(&token, &target_id, visibility)
                        .await
                }
                ModerationContentDomain::Product => {
                    http.update_shop_goods_visibility(&token, &target_id, visibility)
                        .await
                }
                ModerationContentDomain::CodeScene => {
                    http.update_code_scene_visibility(&token, &target_id, visibility)
                        .await
                }
                other => {
                    return Err(CliError::Validation(format!(
                        "Unsupported visibility update domain '{}'",
                        other.as_str()
                    )));
                }
            }
            .map_err(map_moderation_http_err)?;
            let data = serde_json::to_value(&resp)
                .map_err(|e| CliError::Execution(format!("encode visibility response: {e}")))?;
            render_store_outcome(opts, data, 0, None, |_| format_visibility_text(&resp))
        }
    }
}

fn format_models_text(resp: &OfficialModerationModelsResponse) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Fabushi Official AI Moderation Policy");
    let _ = writeln!(out, "  Rubric Version        : {}", resp.rubric_version);
    let _ = writeln!(
        out,
        "  Reviewer Bot          : @{} ({}, uid={})",
        resp.reviewer_bot_username, resp.reviewer_bot_display_name, resp.reviewer_bot_user_id
    );
    let _ = writeln!(
        out,
        "  Local/BYOK Allowed    : {}",
        resp.local_and_byok_allowed
    );
    let _ = writeln!(out, "  Free Models Allowed   : {}", resp.free_models_allowed);
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "{:<22} {:<12} {:<12} {:<10} RATIONALE",
        "MODEL_ID", "VENDOR", "TIER", "CONTEXT"
    );
    let _ = writeln!(out, "{}", "-".repeat(92));
    for m in &resp.official_models {
        let _ = writeln!(
            out,
            "{:<22} {:<12} {:<12} {:<10} {}",
            m.model_id, m.vendor, m.cost_tier, m.context_window, m.rationale
        );
    }
    if !resp.domain_policies.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "{:<18} {:<20} {:<8} {:<8} REVIEWER",
            "DOMAIN", "PRIMARY_MODEL", "OVERALL", "SAFETY"
        );
        let _ = writeln!(out, "{}", "-".repeat(92));
        for p in &resp.domain_policies {
            let _ = writeln!(
                out,
                "{:<18} {:<20} >={:<6} >={:<6} {}",
                p.domain.as_str(),
                p.primary_model_id,
                p.min_overall_score,
                p.min_safety_score,
                p.reviewer_persona_zh
            );
        }
    }
    out
}

fn format_report_result_text(resp: &SubmitContentReportResponse) -> String {
    let mut out = String::new();
    let heading = if resp.takedown_applied {
        "Fabushi Content Report Verified — Content Auto-Taken Down"
    } else {
        "Fabushi Content Report Reviewed — No Policy Violation Confirmed"
    };
    let _ = writeln!(out, "{heading}");
    let _ = writeln!(out, "  Report ID         : {}", resp.report_id);
    let _ = writeln!(out, "  Outcome Status    : {}", resp.status.as_str());
    let _ = writeln!(out, "  Takedown Applied  : {}", resp.takedown_applied);
    let _ = writeln!(out, "  Official Model    : {}", resp.billed_model_id);
    let _ = writeln!(out, "  Billed to Reporter: {}", resp.billed_to_reporter);
    let _ = writeln!(
        out,
        "  AI Score          : {}/100 (confidence={:.2})",
        resp.verdict.overall_score, resp.verdict.confidence
    );
    let _ = writeln!(out, "  Notification Sent : {}", resp.notification_sent);
    if !resp.message_zh.trim().is_empty() {
        let _ = writeln!(out, "  Summary (ZH)      : {}", resp.message_zh.trim());
    }
    if !resp.message_en.trim().is_empty() {
        let _ = writeln!(out, "  Summary (EN)      : {}", resp.message_en.trim());
    }
    out
}

fn format_reports_table(resp: &ContentReportsListResponse) -> String {
    if resp.reports.is_empty() {
        return "No content reports found.\n".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<18} {:<16} {:<20} {:<22} {:<9} MODEL",
        "REPORT_ID", "DOMAIN", "TARGET_ID", "STATUS", "TAKEDOWN"
    );
    let _ = writeln!(out, "{}", "-".repeat(104));
    for r in &resp.reports {
        let _ = writeln!(
            out,
            "{:<18} {:<16} {:<20} {:<22} {:<9} {}",
            r.report_id,
            r.domain.as_str(),
            r.target_id,
            r.status.as_str(),
            r.takedown_applied,
            r.billed_model_id
        );
    }
    out
}

fn format_audits_table(resp: &ModerationAuditsListResponse) -> String {
    if resp.audits.is_empty() {
        return "No moderation audits found.\n".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<18} {:<16} {:<20} {:<16} {:<9} {:<6} MODEL",
        "AUDIT_ID", "DOMAIN", "TARGET_ID", "OUTCOME", "VISIBILITY", "SCORE"
    );
    let _ = writeln!(out, "{}", "-".repeat(108));
    for a in &resp.audits {
        let _ = writeln!(
            out,
            "{:<18} {:<16} {:<20} {:<16} {:<9} {:<6} {}",
            a.audit_id,
            a.domain.as_str(),
            a.target_id,
            a.outcome.as_str(),
            a.visibility.as_str(),
            format!("{}/100", a.overall_score),
            a.model_id
        );
    }
    out
}

fn format_visibility_text(resp: &UpdateContentVisibilityResponse) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Fabushi Content Visibility Updated");
    let _ = writeln!(out, "  Domain               : {}", resp.domain.as_str());
    let _ = writeln!(out, "  Target ID            : {}", resp.target_id);
    let _ = writeln!(out, "  Visibility           : {}", resp.visibility.as_str());
    let _ = writeln!(
        out,
        "  Moderation Triggered : {}",
        resp.moderation_triggered
    );
    if let Some(ref v) = resp.verdict {
        let _ = writeln!(
            out,
            "  Official AI Verdict  : {} ({}/100, model={})",
            v.outcome.as_str(),
            v.overall_score,
            v.model_id
        );
    }
    if !resp.message_zh.trim().is_empty() {
        let _ = writeln!(out, "  Message (ZH)         : {}", resp.message_zh.trim());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_parser::parse_args;
    use crate::registry::{build_default_registry, default_cli_schema};

    fn to_args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn moderation_cli_parses_models_report_reports_audits_visibility_and_help() {
        let registry = build_default_registry();
        let schema = default_cli_schema(&registry);

        let m = parse_args(&to_args(&["moderation", "models", "--json"]), &registry, &schema, None)
            .expect("parse moderation models");
        assert!(matches!(
            m.command,
            CliCommand::Moderation(ModerationCliCommand {
                op: ModerationCliOp::Models
            })
        ));

        let rep = parse_args(
            &to_args(&[
                "moderation",
                "report",
                "--domain",
                "music",
                "--target-id",
                "cr_music_42",
                "--reason",
                "scam",
                "--detail",
                "Phishing link in lyrics",
                "--evidence-url",
                "https://example.com/proof1,https://example.com/proof2",
                "--json",
            ]),
            &registry,
            &schema,
            None,
        )
        .expect("parse moderation report");
        assert!(matches!(
            rep.command,
            CliCommand::Moderation(ModerationCliCommand {
                op: ModerationCliOp::Report {
                    domain: ModerationContentDomain::Music,
                    ref target_id,
                    reason: ReportReasonCategory::ScamOrFraud,
                    ref detail,
                    ref evidence_urls,
                }
            }) if target_id == "cr_music_42"
                && detail == "Phishing link in lyrics"
                && evidence_urls.len() == 2
        ));

        let list_r = parse_args(
            &to_args(&["moderation", "reports", "--limit", "25"]),
            &registry,
            &schema,
            None,
        )
        .expect("parse moderation reports");
        assert!(matches!(
            list_r.command,
            CliCommand::Moderation(ModerationCliCommand {
                op: ModerationCliOp::Reports { limit: Some(25) }
            })
        ));

        let list_a = parse_args(
            &to_args(&["moderation", "audits", "--limit", "10"]),
            &registry,
            &schema,
            None,
        )
        .expect("parse moderation audits");
        assert!(matches!(
            list_a.command,
            CliCommand::Moderation(ModerationCliCommand {
                op: ModerationCliOp::Audits { limit: Some(10) }
            })
        ));

        let vis = parse_args(
            &to_args(&[
                "moderation",
                "visibility",
                "--domain",
                "moment",
                "--target-id",
                "fpost_99",
                "--visibility",
                "private",
            ]),
            &registry,
            &schema,
            None,
        )
        .expect("parse moderation visibility");
        assert!(matches!(
            vis.command,
            CliCommand::Moderation(ModerationCliCommand {
                op: ModerationCliOp::Visibility {
                    domain: ModerationContentDomain::Moment,
                    ref target_id,
                    visibility: ContentVisibility::Private,
                }
            }) if target_id == "fpost_99"
        ));

        // Reject invalid domain / reason / visibility upfront.
        assert!(
            parse_args(
                &to_args(&[
                    "moderation",
                    "report",
                    "--domain",
                    "unknown_domain",
                    "--target-id",
                    "x",
                    "--reason",
                    "spam",
                ]),
                &registry,
                &schema,
                None,
            )
            .is_err()
        );
        assert!(
            parse_args(
                &to_args(&[
                    "moderation",
                    "visibility",
                    "--domain",
                    "music",
                    "--target-id",
                    "x",
                    "--visibility",
                    "private",
                ]),
                &registry,
                &schema,
                None,
            )
            .is_err()
        );

        let help_cmd = parse_args(&to_args(&["moderation", "--help"]), &registry, &schema, None)
            .expect("parse moderation --help");
        assert!(matches!(
            help_cmd.command,
            CliCommand::Help {
                topic: Some(ref t)
            } if t == "moderation"
        ));
        let help_text = crate::help::format_topic_help(&schema, Some("moderation"))
            .expect("moderation help topic");
        assert!(help_text.contains("moderation models"));
        assert!(help_text.contains("moderation report"));
        assert!(help_text.contains("moderation reports"));
    }
}
