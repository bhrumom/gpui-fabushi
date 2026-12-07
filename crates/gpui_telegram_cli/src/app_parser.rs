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

const ALL_APP_SUBS: &str = "open|permissions|init|pack|sign|verify|install|list|info|tools|call|rollback|uninstall|pack-flagship|inspect-url|preflight|publish|submissions|unpublish|republish";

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
