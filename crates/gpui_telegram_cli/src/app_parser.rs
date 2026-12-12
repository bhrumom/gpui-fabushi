#![forbid(unsafe_code)]

//! Argument parsing for `fabushi app <subcommand>` covering Desktop (`open`, `permissions`),
//! `.fapp` lifecycle (`init`, `pack`, `sign`, `verify`, `install`, `list`, `info`,
//! `rollback`, `uninstall`, `pack-flagship`), and Dual-Track Official App Store publishing
//! (`inspect-url`, `preflight`, `publish`, `submissions`, `unpublish`, `republish`).

use crate::cli_parser::{
    GlobalConsumeResult, GlobalOptions, split_flag_eq, take_flag_val, try_consume_global,
};
use crate::error::CliError;
use crate::unified_parser::{AppOp, UnifiedCommand, UnifiedParseOutcome};

const ALL_APP_SUBS: &str = "open|permissions|init|pack|pack-interactive|sign|verify|install|list|info|tools|call|rollback|uninstall|pack-flagship|inspect-url|preflight|publish|submissions|unpublish|republish|domain-challenge|domain-verify|domains|review-queue|review-decision|shortcuts|pull|push|history|diff|revert|bump|channel|fork|github-init|key-sync";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutsCliAction {
    List,
    Add {
        shortcut_id: Option<String>,
        url: String,
        title: Option<String>,
        icon_url: Option<String>,
        icon_emoji: Option<String>,
        category: Option<String>,
        description: Option<String>,
        pinned: bool,
    },
    Remove {
        shortcut_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FappCliOp {
    Init {
        dir: String,
        app_id: Option<String>,
        slug: Option<String>,
        name: Option<String>,
        version: String,
        trust_tier: String,
    },
    Pack {
        dir: String,
        out: Option<String>,
        key: Option<String>,
        key_id: Option<String>,
    },
    PackInteractive {
        input: String,
        app_id: String,
        name: String,
        slug: Option<String>,
        version: String,
        description: Option<String>,
        kind: Option<String>,
        category: Option<String>,
        author: Option<String>,
        controls_hint: Option<String>,
        attribution: Option<String>,
        cover: Option<String>,
        trust_tier: Option<String>,
        out: Option<String>,
        key: Option<String>,
        key_id: Option<String>,
    },
    Sign {
        package: String,
        out: Option<String>,
        key: Option<String>,
        key_id: Option<String>,
        generate_key: bool,
        save_key: Option<String>,
    },
    Verify {
        package: String,
        public_key: Option<String>,
        key_id: Option<String>,
        allow_local_dev: bool,
        allow_community: bool,
    },
    Install {
        package: String,
        apps_dir: Option<String>,
        public_key: Option<String>,
        key_id: Option<String>,
        allow_local_dev: bool,
        allow_community: bool,
        approve_diff: bool,
        pin: bool,
    },
    List {
        apps_dir: Option<String>,
    },
    Info {
        app_id: String,
        apps_dir: Option<String>,
    },
    Tools {
        app_id: String,
        apps_dir: Option<String>,
    },
    Call {
        app_id: String,
        tool: String,
        args_json: Option<String>,
        files: Vec<String>,
        apps_dir: Option<String>,
    },
    Rollback {
        app_id: String,
        apps_dir: Option<String>,
    },
    Uninstall {
        app_id: String,
        apps_dir: Option<String>,
        purge_data: bool,
    },
    PackFlagship {
        out: Option<String>,
        key: Option<String>,
        key_id: Option<String>,
        unsigned: bool,
    },
    InspectUrl {
        url: String,
    },
    Preflight {
        target: String,
        allow_local_dev: bool,
        allow_community: bool,
    },
    Publish {
        target: String,
        name: Option<String>,
        description: Option<String>,
        category: Option<String>,
        tags: Option<Vec<String>>,
        tagline: Option<String>,
        privacy_disclosure: Option<String>,
        release_notes: Option<String>,
        channel: Option<String>,
        source_rev_id: Option<String>,
        visibility: Option<String>,
        confirm_review_quota: bool,
        provider: Option<String>,
        model: Option<String>,
        api_base_url: Option<String>,
        api_key: Option<String>,
        data_dir: Option<String>,
    },
    Submissions,
    Unpublish {
        app_id: String,
        reason: Option<String>,
    },
    Republish {
        app_id: String,
    },
    DomainChallenge {
        host_or_url: String,
    },
    DomainVerify {
        challenge_id: String,
        method: Option<String>,
    },
    Domains,
    ReviewQueue {
        status: Option<String>,
    },
    ReviewDecision {
        app_id: String,
        decision: String,
        notes: Option<String>,
        reason_codes: Vec<String>,
        version: Option<String>,
    },
    Shortcuts {
        action: ShortcutsCliAction,
    },
    Pull {
        app_id: String,
        dir: Option<String>,
        rev: Option<String>,
    },
    Push {
        dir: String,
        message: Option<String>,
        app_id: Option<String>,
        expected_parent: Option<String>,
    },
    History {
        app_id: Option<String>,
        local_dir: Option<String>,
        limit: usize,
    },
    Diff {
        app_id: String,
        from: Option<String>,
        to: Option<String>,
    },
    Revert {
        app_id: String,
        rev_id: String,
        message: Option<String>,
        expected_parent: Option<String>,
        local_dir: Option<String>,
    },
    Bump {
        dir: String,
        bump: Option<String>,
        version: Option<String>,
        notes: Option<String>,
        tag: bool,
    },
    Channel {
        app_id: String,
        channel: String,
        version: String,
        reason: Option<String>,
    },
    Fork {
        app_id: String,
        slug: String,
        name: Option<String>,
        description: Option<String>,
        pull_dir: Option<String>,
    },
    GithubInit {
        dir: String,
        repo: Option<String>,
        allow_remix: bool,
        push: bool,
    },
    KeySync {
        direction: String,
        vault_key: Option<String>,
        data_dir: Option<String>,
    },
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

pub fn parse_app_command(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    while idx < args.len() && args[idx].starts_with('-') {
        if !consume_global(args, &mut idx, opts, &mut help, &mut version)? {
            return Err(CliError::Usage(format!(
                "Unknown flag '{}' for 'app'. Run 'fabushi app --help' for usage.",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let Some(sub) = args.get(idx).map(String::as_str) else {
        return Err(CliError::Usage(format!(
            "Subcommand 'app' requires <{ALL_APP_SUBS}>. Run 'fabushi app --help' for usage."
        )));
    };
    idx += 1;

    match sub {
        "open" | "permissions" => {
            let mut pos = Vec::new();
            while idx < args.len() {
                if args[idx].starts_with('-') {
                    if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                        continue;
                    }
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app {sub}'",
                        args[idx]
                    )));
                }
                pos.push(args[idx].clone());
                idx += 1;
            }
            if version {
                return Ok(UnifiedParseOutcome::Version);
            }
            if help {
                return Ok(UnifiedParseOutcome::Help("app".into()));
            }
            if let Some(extra) = pos.first() {
                return Err(CliError::Usage(format!(
                    "Unexpected argument '{extra}' for 'app'"
                )));
            }
            let op = if sub == "open" {
                AppOp::Open
            } else {
                AppOp::Permissions
            };
            Ok(UnifiedParseOutcome::Command(UnifiedCommand::App { op }))
        }
        "init" => parse_init(args, idx, opts, help),
        "pack" => parse_pack(args, idx, opts, help),
        "pack-interactive" => parse_pack_interactive(args, idx, opts, help),
        "sign" => parse_sign(args, idx, opts, help),
        "verify" => parse_verify(args, idx, opts, help),
        "install" => parse_install(args, idx, opts, help),
        "list" => parse_list(args, idx, opts, help),
        "info" => parse_target_id_cmd("info", args, idx, opts, help),
        "tools" => parse_target_id_cmd("tools", args, idx, opts, help),
        "call" => parse_call(args, idx, opts, help),
        "rollback" => parse_target_id_cmd("rollback", args, idx, opts, help),
        "uninstall" => parse_uninstall(args, idx, opts, help),
        "pack-flagship" => parse_pack_flagship(args, idx, opts, help),
        "inspect-url" => parse_inspect_url(args, idx, opts, help),
        "preflight" => parse_preflight(args, idx, opts, help),
        "publish" => parse_publish(args, idx, opts, help),
        "submissions" => parse_submissions(args, idx, opts, help),
        "unpublish" => parse_unpublish(args, idx, opts, help),
        "republish" => parse_republish(args, idx, opts, help),
        "domain-challenge" => parse_domain_challenge(args, idx, opts, help),
        "domain-verify" => parse_domain_verify(args, idx, opts, help),
        "domains" => parse_domains(args, idx, opts, help),
        "review-queue" => parse_review_queue(args, idx, opts, help),
        "review-decision" => parse_review_decision(args, idx, opts, help),
        "shortcuts" => parse_shortcuts(args, idx, opts, help),
        "pull" => parse_pull(args, idx, opts, help),
        "push" => parse_push(args, idx, opts, help),
        "history" => parse_history(args, idx, opts, help),
        "diff" => parse_diff(args, idx, opts, help),
        "revert" => parse_revert(args, idx, opts, help),
        "bump" => parse_bump(args, idx, opts, help),
        "channel" => parse_channel(args, idx, opts, help),
        "fork" => parse_fork(args, idx, opts, help),
        "github-init" => parse_github_init(args, idx, opts, help),
        "key-sync" => parse_key_sync(args, idx, opts, help),
        other => Err(CliError::UnknownCommand(format!(
            "Unknown app subcommand '{other}' (expected: {ALL_APP_SUBS}). Run 'fabushi app --help' for usage."
        ))),
    }
}

fn parse_init(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut dir = None;
    let mut app_id = None;
    let mut slug = None;
    let mut name = None;
    let mut app_ver = "0.1.0".to_string();
    let mut trust_tier = "localDev".to_string();
    while idx < args.len() {
        if args[idx].starts_with('-') {
            let (flag, eq) = split_flag_eq(&args[idx]);
            if matches!(flag, "--version" | "--app-version") {
                app_ver = take_flag_val(args, &mut idx, flag, eq)?;
                idx += 1;
                continue;
            }
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            match flag {
                "--id" => app_id = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--slug" => slug = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--name" => name = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--trust-tier" => trust_tier = take_flag_val(args, &mut idx, flag, eq)?,
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app init'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if dir.is_none() {
            dir = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app init'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let dir = dir.ok_or_else(|| CliError::Usage("'app init' requires <DIR>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Init {
            dir,
            app_id,
            slug,
            name,
            version: app_ver,
            trust_tier,
        }),
    }))
}

fn parse_pack(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut dir = None;
    let mut out = None;
    let mut key = None;
    let mut key_id = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--out" | "-o" => out = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--key" | "--signing-key" => key = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--key-id" => key_id = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app pack'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if dir.is_none() {
            dir = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app pack'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let dir = dir.ok_or_else(|| CliError::Usage("'app pack' requires <DIR>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Pack {
            dir,
            out,
            key,
            key_id,
        }),
    }))
}

fn parse_pack_interactive(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version_flag = false;
    let mut input = None;
    let mut app_id = None;
    let mut name = None;
    let mut slug = None;
    let mut app_ver = "1.0.0".to_string();
    let mut description = None;
    let mut kind = None;
    let mut category = None;
    let mut author = None;
    let mut controls_hint = None;
    let mut attribution = None;
    let mut cover = None;
    let mut trust_tier = None;
    let mut out = None;
    let mut key = None;
    let mut key_id = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            let (flag, eq) = split_flag_eq(&args[idx]);
            if matches!(flag, "--version" | "--app-version") {
                app_ver = take_flag_val(args, &mut idx, flag, eq)?;
                idx += 1;
                continue;
            }
            if consume_global(args, &mut idx, opts, &mut help, &mut version_flag)? {
                continue;
            }
            match flag {
                "--id" | "--app-id" => app_id = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--name" | "--title" => name = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--slug" => slug = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--description" | "--desc" => {
                    description = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--kind" | "--asset-kind" => kind = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--category" => category = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--author" => author = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--controls-hint" => {
                    controls_hint = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--attribution" => attribution = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--cover" => cover = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--trust-tier" => trust_tier = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--out" | "-o" => out = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--key" | "--signing-key" => key = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--key-id" => key_id = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app pack-interactive'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if input.is_none() {
            input = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app pack-interactive'",
                args[idx]
            )));
        }
    }
    if version_flag {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let input = input.ok_or_else(|| {
        CliError::Usage("'app pack-interactive' requires <INPUT_HTML_OR_DIR>".into())
    })?;
    let app_id = app_id.ok_or_else(|| {
        CliError::Usage("'app pack-interactive' requires --id <APP_ID>".into())
    })?;
    let name = name.ok_or_else(|| {
        CliError::Usage("'app pack-interactive' requires --name <NAME>".into())
    })?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::PackInteractive {
            input,
            app_id,
            name,
            slug,
            version: app_ver,
            description,
            kind,
            category,
            author,
            controls_hint,
            attribution,
            cover,
            trust_tier,
            out,
            key,
            key_id,
        }),
    }))
}

fn parse_sign(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut package = None;
    let mut out = None;
    let mut key = None;
    let mut key_id = None;
    let mut generate_key = false;
    let mut save_key = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--out" | "-o" => out = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--key" | "--signing-key" => key = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--key-id" => key_id = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--generate-key" => generate_key = true,
                "--save-key" => save_key = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app sign'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if package.is_none() {
            package = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app sign'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let package =
        package.ok_or_else(|| CliError::Usage("'app sign' requires <PACKAGE.fapp>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Sign {
            package,
            out,
            key,
            key_id,
            generate_key,
            save_key,
        }),
    }))
}

fn parse_verify(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut package = None;
    let mut public_key = None;
    let mut key_id = None;
    let mut allow_local_dev = false;
    let mut allow_community = false;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--public-key" => public_key = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--key-id" => key_id = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--allow-local-dev" => allow_local_dev = true,
                "--allow-community" => allow_community = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app verify'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if package.is_none() {
            package = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app verify'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let package =
        package.ok_or_else(|| CliError::Usage("'app verify' requires <PACKAGE.fapp>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Verify {
            package,
            public_key,
            key_id,
            allow_local_dev,
            allow_community,
        }),
    }))
}

fn parse_install(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut package = None;
    let mut apps_dir = None;
    let mut public_key = None;
    let mut key_id = None;
    let mut allow_local_dev = false;
    let mut allow_community = false;
    let mut approve_diff = false;
    let mut pin = false;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--apps-dir" => apps_dir = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--public-key" => public_key = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--key-id" => key_id = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--allow-local-dev" => allow_local_dev = true,
                "--allow-community" => allow_community = true,
                "--approve-diff" => approve_diff = true,
                "--pin" => pin = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app install'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if package.is_none() {
            package = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app install'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let package =
        package.ok_or_else(|| CliError::Usage("'app install' requires <PACKAGE.fapp>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Install {
            package,
            apps_dir,
            public_key,
            key_id,
            allow_local_dev,
            allow_community,
            approve_diff: approve_diff || opts.approve,
            pin,
        }),
    }))
}

fn parse_list(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut apps_dir = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--apps-dir" => apps_dir = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app list'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app list'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::List { apps_dir }),
    }))
}

fn parse_target_id_cmd(
    sub: &str,
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    let mut apps_dir = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--apps-dir" => apps_dir = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app {sub}'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app {sub}'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id = app_id.ok_or_else(|| CliError::Usage(format!("'app {sub}' requires <APP_ID>")))?;
    let fapp_op = match sub {
        "info" => FappCliOp::Info { app_id, apps_dir },
        "tools" => FappCliOp::Tools { app_id, apps_dir },
        _ => FappCliOp::Rollback { app_id, apps_dir },
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(fapp_op),
    }))
}

fn parse_call(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    let mut tool = None;
    let mut args_json = None;
    let mut files = Vec::new();
    let mut apps_dir = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--args" | "--params" => args_json = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--file" => files.push(take_flag_val(args, &mut idx, flag, eq)?),
                "--apps-dir" => apps_dir = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app call'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else if tool.is_none() {
            tool = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app call'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id = app_id
        .ok_or_else(|| CliError::Usage("'app call' requires <APP_ID> <TOOL>".to_string()))?;
    let tool = tool
        .ok_or_else(|| CliError::Usage("'app call' requires <APP_ID> <TOOL>".to_string()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Call {
            app_id,
            tool,
            args_json,
            files,
            apps_dir,
        }),
    }))
}

fn parse_uninstall(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    let mut apps_dir = None;
    let mut purge_data = false;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--apps-dir" => apps_dir = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--purge-data" => purge_data = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app uninstall'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app uninstall'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id =
        app_id.ok_or_else(|| CliError::Usage("'app uninstall' requires <APP_ID>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Uninstall {
            app_id,
            apps_dir,
            purge_data,
        }),
    }))
}

fn parse_pack_flagship(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut out = None;
    let mut key = None;
    let mut key_id = None;
    let mut unsigned = false;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--out" | "-o" => out = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--key" | "--signing-key" => key = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--key-id" => key_id = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--unsigned" => unsigned = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app pack-flagship'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if out.is_none() {
            out = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app pack-flagship'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::PackFlagship {
            out,
            key,
            key_id,
            unsigned,
        }),
    }))
}

fn parse_inspect_url(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut url = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            return Err(CliError::Usage(format!(
                "Unknown flag '{}' for 'app inspect-url'",
                args[idx]
            )));
        } else if url.is_none() {
            url = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app inspect-url'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let url = url.ok_or_else(|| CliError::Usage("'app inspect-url' requires <URL>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::InspectUrl { url }),
    }))
}

fn parse_preflight(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut target = None;
    let mut allow_local_dev = true;
    let mut allow_community = true;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--allow-local-dev" if eq.is_none() => allow_local_dev = true,
                "--strict" if eq.is_none() => allow_local_dev = false,
                "--allow-community" if eq.is_none() => allow_community = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app preflight'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if target.is_none() {
            target = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app preflight'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let target = target.ok_or_else(|| {
        CliError::Usage("'app preflight' requires <URL|DIR|PACKAGE.fapp>".into())
    })?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Preflight {
            target,
            allow_local_dev,
            allow_community,
        }),
    }))
}

fn parse_publish(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut target = None;
    let mut name = None;
    let mut description = None;
    let mut category = None;
    let mut tags: Vec<String> = Vec::new();
    let mut has_tags = false;
    let mut tagline = None;
    let mut privacy_disclosure = None;
    let mut release_notes = None;
    let mut channel = None;
    let mut source_rev_id = None;
    let mut visibility = None;
    let mut confirm_review_quota = false;
    let mut provider = None;
    let mut model = None;
    let mut api_base_url = None;
    let mut api_key = None;
    let mut data_dir = None;

    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--name" => name = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--description" | "--desc" => {
                    description = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--category" => category = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--tags" => {
                    let raw = take_flag_val(args, &mut idx, flag, eq)?;
                    has_tags = true;
                    for piece in raw.split(',') {
                        let cleaned = piece.trim().to_string();
                        if !cleaned.is_empty() && !tags.iter().any(|t| t == &cleaned) {
                            tags.push(cleaned);
                        }
                    }
                }
                "--tagline" => tagline = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--privacy-disclosure" => {
                    privacy_disclosure = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--release-notes" => {
                    release_notes = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--channel" => channel = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--source-rev-id" | "--rev" => {
                    source_rev_id = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--visibility" => visibility = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--confirm-review-quota" if eq.is_none() => confirm_review_quota = true,
                "--provider" => provider = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--model" => model = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--api-base-url" => api_base_url = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--api-key" => api_key = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--data-dir" => data_dir = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app publish'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if target.is_none() {
            target = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app publish'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let target = target.ok_or_else(|| {
        CliError::Usage("'app publish' requires <URL|DIR|PACKAGE.fapp>".into())
    })?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Publish {
            target,
            name,
            description,
            category,
            tags: has_tags.then_some(tags),
            tagline,
            privacy_disclosure,
            release_notes,
            channel,
            source_rev_id,
            visibility,
            confirm_review_quota,
            provider,
            model,
            api_base_url,
            api_key,
            data_dir,
        }),
    }))
}

fn parse_submissions(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            return Err(CliError::Usage(format!(
                "Unknown flag '{}' for 'app submissions'",
                args[idx]
            )));
        }
        return Err(CliError::Usage(format!(
            "Unexpected argument '{}' for 'app submissions'",
            args[idx]
        )));
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Submissions),
    }))
}

fn parse_unpublish(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    let mut reason = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--reason" => reason = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app unpublish'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app unpublish'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id =
        app_id.ok_or_else(|| CliError::Usage("'app unpublish' requires <APP_ID>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Unpublish { app_id, reason }),
    }))
}

fn parse_republish(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            return Err(CliError::Usage(format!(
                "Unknown flag '{}' for 'app republish'",
                args[idx]
            )));
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app republish'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id =
        app_id.ok_or_else(|| CliError::Usage("'app republish' requires <APP_ID>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Republish { app_id }),
    }))
}

fn parse_pull(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    let mut dir = None;
    let mut rev = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--dir" => dir = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--rev" | "--rev-id" => rev = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app pull'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app pull'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id = app_id.ok_or_else(|| CliError::Usage("'app pull' requires <APP_ID>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Pull { app_id, dir, rev }),
    }))
}

fn parse_push(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut dir = None;
    let mut message = None;
    let mut app_id = None;
    let mut expected_parent = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "-m" | "--message" => message = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--app-id" => app_id = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--expected-parent" => {
                    expected_parent = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app push'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if dir.is_none() {
            dir = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app push'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let dir = dir.ok_or_else(|| CliError::Usage("'app push' requires <DIR>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Push {
            dir,
            message,
            app_id,
            expected_parent,
        }),
    }))
}

fn parse_history(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    let mut local_dir = None;
    let mut limit: usize = 50;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            let (flag, eq) = split_flag_eq(&args[idx]);
            // Intercept `--local <DIR>` BEFORE consume_global (which treats `--local` as a boolean flag).
            if flag == "--local" {
                local_dir = Some(take_flag_val(args, &mut idx, flag, eq)?);
                idx += 1;
                continue;
            }
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            match flag {
                "--limit" => {
                    let raw = take_flag_val(args, &mut idx, flag, eq)?;
                    limit = raw.trim().parse::<usize>().map_err(|_| {
                        CliError::Validation(format!(
                            "Invalid --limit '{raw}' for 'app history' (expected positive integer)"
                        ))
                    })?;
                }
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app history'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app history'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    if app_id.is_none() && local_dir.is_none() {
        return Err(CliError::Usage(
            "'app history' requires <APP_ID> or --local <DIR>".into(),
        ));
    }
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::History {
            app_id,
            local_dir,
            limit,
        }),
    }))
}

fn parse_diff(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    let mut from = None;
    let mut to = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--from" => from = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--to" => to = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app diff'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app diff'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id = app_id.ok_or_else(|| CliError::Usage("'app diff' requires <APP_ID>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Diff { app_id, from, to }),
    }))
}

fn parse_revert(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    let mut rev_id = None;
    let mut message = None;
    let mut expected_parent = None;
    let mut local_dir = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            let (flag, eq) = split_flag_eq(&args[idx]);
            if flag == "--local" {
                local_dir = Some(take_flag_val(args, &mut idx, flag, eq)?);
                idx += 1;
                continue;
            }
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            match flag {
                "-m" | "--message" => message = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--expected-parent" => {
                    expected_parent = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app revert'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else if rev_id.is_none() {
            rev_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app revert'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id =
        app_id.ok_or_else(|| CliError::Usage("'app revert' requires <APP_ID> <REV_ID>".into()))?;
    let rev_id =
        rev_id.ok_or_else(|| CliError::Usage("'app revert' requires <APP_ID> <REV_ID>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Revert {
            app_id,
            rev_id,
            message,
            expected_parent,
            local_dir,
        }),
    }))
}

fn parse_bump(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut cli_version = false;
    let mut dir = None;
    let mut bump: Option<String> = None;
    let mut target_version = None;
    let mut notes = None;
    let mut tag = false;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            let (flag, eq) = split_flag_eq(&args[idx]);
            // Intercept `--version <SEMVER>` BEFORE consume_global!
            if matches!(flag, "--version" | "--app-version") {
                target_version = Some(take_flag_val(args, &mut idx, flag, eq)?);
                idx += 1;
                continue;
            }
            if consume_global(args, &mut idx, opts, &mut help, &mut cli_version)? {
                continue;
            }
            match flag {
                "--patch" if eq.is_none() => {
                    if bump.replace("patch".to_string()).is_some() {
                        return Err(CliError::Usage(
                            "Specify only one of --patch, --minor, or --major for 'app bump'"
                                .into(),
                        ));
                    }
                }
                "--minor" if eq.is_none() => {
                    if bump.replace("minor".to_string()).is_some() {
                        return Err(CliError::Usage(
                            "Specify only one of --patch, --minor, or --major for 'app bump'"
                                .into(),
                        ));
                    }
                }
                "--major" if eq.is_none() => {
                    if bump.replace("major".to_string()).is_some() {
                        return Err(CliError::Usage(
                            "Specify only one of --patch, --minor, or --major for 'app bump'"
                                .into(),
                        ));
                    }
                }
                "--bump" => bump = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--notes" | "--release-notes" => {
                    notes = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--tag" if eq.is_none() => tag = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app bump'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if dir.is_none() {
            dir = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app bump'",
                args[idx]
            )));
        }
    }
    if cli_version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let dir = dir.ok_or_else(|| CliError::Usage("'app bump' requires <DIR>".into()))?;
    if bump.is_none() && target_version.is_none() {
        return Err(CliError::Usage(
            "'app bump' requires --patch, --minor, --major, or --version <SEMVER>".into(),
        ));
    }
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Bump {
            dir,
            bump,
            version: target_version,
            notes,
            tag,
        }),
    }))
}

fn parse_channel(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut cli_version = false;
    let mut app_id = None;
    let mut channel = None;
    let mut target_version = None;
    let mut reason = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            let (flag, eq) = split_flag_eq(&args[idx]);
            // Intercept `--version <VER>` BEFORE consume_global!
            if matches!(flag, "--version" | "--app-version") {
                target_version = Some(take_flag_val(args, &mut idx, flag, eq)?);
                idx += 1;
                continue;
            }
            if consume_global(args, &mut idx, opts, &mut help, &mut cli_version)? {
                continue;
            }
            match flag {
                "--channel" => channel = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--reason" => reason = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app channel'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app channel'",
                args[idx]
            )));
        }
    }
    if cli_version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id =
        app_id.ok_or_else(|| CliError::Usage("'app channel' requires <APP_ID>".into()))?;
    let channel = channel.ok_or_else(|| {
        CliError::Usage("'app channel' requires --channel stable|beta".into())
    })?;
    let version = target_version
        .ok_or_else(|| CliError::Usage("'app channel' requires --version <VER>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Channel {
            app_id,
            channel,
            version,
            reason,
        }),
    }))
}

fn parse_fork(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    let mut slug = None;
    let mut name = None;
    let mut description = None;
    let mut pull_dir = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--slug" => slug = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--name" => name = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--description" | "--desc" => {
                    description = Some(take_flag_val(args, &mut idx, flag, eq)?)
                }
                "--pull-dir" => pull_dir = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app fork'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app fork'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id = app_id.ok_or_else(|| CliError::Usage("'app fork' requires <APP_ID>".into()))?;
    let slug = slug.ok_or_else(|| CliError::Usage("'app fork' requires --slug <NEW_SLUG>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Fork {
            app_id,
            slug,
            name,
            description,
            pull_dir,
        }),
    }))
}

fn parse_github_init(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut dir = None;
    let mut repo = None;
    let mut allow_remix = false;
    let mut push = false;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--repo" => repo = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--allow-remix" if eq.is_none() => allow_remix = true,
                "--push" if eq.is_none() => push = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app github-init'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if dir.is_none() {
            dir = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app github-init'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let dir = dir.ok_or_else(|| CliError::Usage("'app github-init' requires <DIR>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::GithubInit {
            dir,
            repo,
            allow_remix,
            push,
        }),
    }))
}

fn parse_key_sync(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut direction: Option<String> = None;
    let mut vault_key = None;
    let mut data_dir = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--direction" => direction = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--vault-key" => vault_key = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--data-dir" => data_dir = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app key-sync'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if direction.is_none() {
            direction = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app key-sync'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let direction = direction.unwrap_or_else(|| "push".to_string());
    let dir_norm = direction.trim().to_ascii_lowercase();
    if !matches!(dir_norm.as_str(), "push" | "pull") {
        return Err(CliError::Usage(format!(
            "Invalid direction '{direction}' for 'app key-sync' (expected: push or pull)"
        )));
    }
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::KeySync {
            direction: dir_norm,
            vault_key,
            data_dir,
        }),
    }))
}

fn parse_domain_challenge(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut host_or_url = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            return Err(CliError::Usage(format!(
                "Unknown flag '{}' for 'app domain-challenge'",
                args[idx]
            )));
        } else if host_or_url.is_none() {
            host_or_url = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app domain-challenge'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let host_or_url = host_or_url
        .ok_or_else(|| CliError::Usage("'app domain-challenge' requires <HOST_OR_URL>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::DomainChallenge { host_or_url }),
    }))
}

fn parse_domain_verify(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut challenge_id = None;
    let mut method = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--method" | "-m" => method = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app domain-verify'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if challenge_id.is_none() {
            challenge_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app domain-verify'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let challenge_id = challenge_id
        .ok_or_else(|| CliError::Usage("'app domain-verify' requires <CHALLENGE_ID>".into()))?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::DomainVerify {
            challenge_id,
            method,
        }),
    }))
}

fn parse_domains(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            return Err(CliError::Usage(format!(
                "Unknown flag '{}' for 'app domains'",
                args[idx]
            )));
        }
        return Err(CliError::Usage(format!(
            "Unexpected argument '{}' for 'app domains'",
            args[idx]
        )));
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::Domains),
    }))
}

fn parse_review_queue(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut status = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            let (flag, eq) = split_flag_eq(&args[idx]);
            match flag {
                "--status" => status = Some(take_flag_val(args, &mut idx, flag, eq)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app review-queue'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app review-queue'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::ReviewQueue { status }),
    }))
}

fn parse_review_decision(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    let mut app_id = None;
    let mut decision = None;
    let mut notes = None;
    let mut reason_codes: Vec<String> = Vec::new();
    let mut app_version = None;
    while idx < args.len() {
        if args[idx].starts_with('-') {
            let (flag, eq) = split_flag_eq(&args[idx]);
            if matches!(flag, "--app-version" | "--target-version") {
                app_version = Some(take_flag_val(args, &mut idx, flag, eq)?);
                idx += 1;
                continue;
            }
            if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                continue;
            }
            match flag {
                "--decision" | "-d" => decision = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--notes" | "--note" => notes = Some(take_flag_val(args, &mut idx, flag, eq)?),
                "--reason" | "--reason-code" | "--reason-codes" => {
                    let raw = take_flag_val(args, &mut idx, flag, eq)?;
                    for piece in raw.split(',') {
                        let cleaned = piece.trim().to_string();
                        if !cleaned.is_empty() && !reason_codes.iter().any(|r| r == &cleaned) {
                            reason_codes.push(cleaned);
                        }
                    }
                }
                _ => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app review-decision'",
                        args[idx]
                    )));
                }
            }
            idx += 1;
        } else if app_id.is_none() {
            app_id = Some(args[idx].clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}' for 'app review-decision'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }
    let app_id = app_id.ok_or_else(|| {
        CliError::Usage(
            "'app review-decision' requires <APP_ID> --decision <approve|request_changes|reject|suspend|revoke>"
                .into(),
        )
    })?;
    let decision = decision.ok_or_else(|| {
        CliError::Usage(
            "'app review-decision' requires --decision <approve|request_changes|reject|suspend|revoke>"
                .into(),
        )
    })?;
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
        op: AppOp::Fapp(FappCliOp::ReviewDecision {
            app_id,
            decision,
            notes,
            reason_codes,
            version: app_version,
        }),
    }))
}

fn parse_shortcuts(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut version = false;
    while idx < args.len() && args[idx].starts_with('-') {
        if !consume_global(args, &mut idx, opts, &mut help, &mut version)? {
            return Err(CliError::Usage(format!(
                "Unknown flag '{}' for 'app shortcuts'",
                args[idx]
            )));
        }
    }
    if version {
        return Ok(UnifiedParseOutcome::Version);
    }
    if help {
        return Ok(UnifiedParseOutcome::Help("app".into()));
    }

    let action_token = args.get(idx).map(String::as_str).unwrap_or("list");
    if idx < args.len() {
        idx += 1;
    }

    match action_token {
        "list" | "ls" => {
            while idx < args.len() {
                if args[idx].starts_with('-') {
                    if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                        continue;
                    }
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{}' for 'app shortcuts list'",
                        args[idx]
                    )));
                }
                return Err(CliError::Usage(format!(
                    "Unexpected argument '{}' for 'app shortcuts list'",
                    args[idx]
                )));
            }
            if version {
                return Ok(UnifiedParseOutcome::Version);
            }
            if help {
                return Ok(UnifiedParseOutcome::Help("app".into()));
            }
            Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Shortcuts {
                    action: ShortcutsCliAction::List,
                }),
            }))
        }
        "add" | "upsert" => {
            let mut shortcut_id = None;
            let mut url = None;
            let mut title = None;
            let mut icon_url = None;
            let mut icon_emoji = None;
            let mut category = None;
            let mut description = None;
            let mut pinned = false;
            while idx < args.len() {
                if args[idx].starts_with('-') {
                    if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                        continue;
                    }
                    let (flag, eq) = split_flag_eq(&args[idx]);
                    match flag {
                        "--id" | "--shortcut-id" => {
                            shortcut_id = Some(take_flag_val(args, &mut idx, flag, eq)?)
                        }
                        "--url" => url = Some(take_flag_val(args, &mut idx, flag, eq)?),
                        "--title" | "--name" => {
                            title = Some(take_flag_val(args, &mut idx, flag, eq)?)
                        }
                        "--icon-url" => icon_url = Some(take_flag_val(args, &mut idx, flag, eq)?),
                        "--icon-emoji" => {
                            icon_emoji = Some(take_flag_val(args, &mut idx, flag, eq)?)
                        }
                        "--category" => category = Some(take_flag_val(args, &mut idx, flag, eq)?),
                        "--description" | "--desc" => {
                            description = Some(take_flag_val(args, &mut idx, flag, eq)?)
                        }
                        "--pinned" | "--pin" if eq.is_none() => pinned = true,
                        _ => {
                            return Err(CliError::Usage(format!(
                                "Unknown flag '{}' for 'app shortcuts add'",
                                args[idx]
                            )));
                        }
                    }
                    idx += 1;
                } else if url.is_none() {
                    url = Some(args[idx].clone());
                    idx += 1;
                } else if title.is_none() {
                    title = Some(args[idx].clone());
                    idx += 1;
                } else {
                    return Err(CliError::Usage(format!(
                        "Unexpected argument '{}' for 'app shortcuts add'",
                        args[idx]
                    )));
                }
            }
            if version {
                return Ok(UnifiedParseOutcome::Version);
            }
            if help {
                return Ok(UnifiedParseOutcome::Help("app".into()));
            }
            let url = url.ok_or_else(|| {
                CliError::Usage("'app shortcuts add' requires <URL> [--title TITLE] [--id ID]".into())
            })?;
            Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Shortcuts {
                    action: ShortcutsCliAction::Add {
                        shortcut_id,
                        url,
                        title,
                        icon_url,
                        icon_emoji,
                        category,
                        description,
                        pinned,
                    },
                }),
            }))
        }
        "remove" | "rm" | "delete" => {
            let mut shortcut_id = None;
            while idx < args.len() {
                if args[idx].starts_with('-') {
                    if consume_global(args, &mut idx, opts, &mut help, &mut version)? {
                        continue;
                    }
                    let (flag, eq) = split_flag_eq(&args[idx]);
                    match flag {
                        "--id" | "--shortcut-id" => {
                            shortcut_id = Some(take_flag_val(args, &mut idx, flag, eq)?)
                        }
                        _ => {
                            return Err(CliError::Usage(format!(
                                "Unknown flag '{}' for 'app shortcuts remove'",
                                args[idx]
                            )));
                        }
                    }
                    idx += 1;
                } else if shortcut_id.is_none() {
                    shortcut_id = Some(args[idx].clone());
                    idx += 1;
                } else {
                    return Err(CliError::Usage(format!(
                        "Unexpected argument '{}' for 'app shortcuts remove'",
                        args[idx]
                    )));
                }
            }
            if version {
                return Ok(UnifiedParseOutcome::Version);
            }
            if help {
                return Ok(UnifiedParseOutcome::Help("app".into()));
            }
            let shortcut_id = shortcut_id.ok_or_else(|| {
                CliError::Usage("'app shortcuts remove' requires <SHORTCUT_ID>".into())
            })?;
            Ok(UnifiedParseOutcome::Command(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Shortcuts {
                    action: ShortcutsCliAction::Remove { shortcut_id },
                }),
            }))
        }
        other => Err(CliError::Usage(format!(
            "Unknown 'app shortcuts' action '{other}' (expected: list|add|remove)"
        ))),
    }
}

#[cfg(test)]
mod pack_interactive_tests {
    use super::*;

    #[test]
    fn parses_app_pack_interactive_flags_and_positional() {
        let args: Vec<String> = vec![
            "pack-interactive",
            "world-slices-xl.html",
            "--id",
            "io.fabushi.showcase.world-slices-xl",
            "--name",
            "World Slices XL",
            "--kind",
            "scene3d",
            "--category",
            "entertainment",
            "--out",
            "world-slices-xl.fapp",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let mut opts = GlobalOptions::from_env();
        let parsed = parse_app_command(&args, 0, &mut opts, false).expect("parse pack-interactive");
        match parsed {
            UnifiedParseOutcome::Command(UnifiedCommand::App {
                op:
                    AppOp::Fapp(FappCliOp::PackInteractive {
                        input,
                        app_id,
                        name,
                        kind,
                        category,
                        out,
                        ..
                    }),
            }) => {
                assert_eq!(input, "world-slices-xl.html");
                assert_eq!(app_id, "io.fabushi.showcase.world-slices-xl");
                assert_eq!(name, "World Slices XL");
                assert_eq!(kind.as_deref(), Some("scene3d"));
                assert_eq!(category.as_deref(), Some("entertainment"));
                assert_eq!(out.as_deref(), Some("world-slices-xl.fapp"));
            }
            _ => panic!("unexpected parse outcome for app pack-interactive"),
        }
    }
}
