//! Pure headless Fabushi UI spec evaluation commands (`fabushi avatar-eval`, `fabushi theme-eval`,
//! `fabushi ui-probe`) powered directly by `fabushi_ui_specs` (zero GPUI or `openbot_*` deps).
//!
//! Also preserves thin compatibility routing for legacy `openbot`/`runtime` CLI prefixes.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use fabushi_ui_specs::avatar::{
    AvatarEvalError, AvatarEvalRequest, evaluate_avatar_spec, parse_pointer_kind,
    parse_pointer_pair,
};
use fabushi_ui_specs::theme::{ThemeEvalRequest, ThemePaletteError, evaluate_theme_spec};
use fabushi_ui_specs::ui_probe::{LiveFusionSnapshot, UiProbeError, evaluate_ui_probe};
use serde_json::{Value, json};

use crate::cli_parser::{CliCommand, GlobalOptions, OutputFormat, ParsedCli, split_flag_eq};
use crate::envelope::{CliOutcome, format_json, ok_envelope};
use crate::error::CliError;

fn generate_uuid_v4() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = u64::from(std::process::id());
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u64(pid);
    h1.write_u64(seq);
    h1.write_u128(nanos);
    let hi = h1.finish();
    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(hi ^ seq.rotate_left(17));
    h2.write_u128(nanos.rotate_right(29));
    let lo = h2.finish();
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&hi.to_be_bytes());
    b[8..].copy_from_slice(&lo.to_be_bytes());
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15]
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiEvalFlags {
    pub values: BTreeMap<String, String>,
    pub bools: BTreeSet<String>,
}

impl UiEvalFlags {
    pub fn get(&self, flag: &str) -> Option<&str> {
        self.values.get(flag).map(String::as_str)
    }

    pub fn has(&self, flag: &str) -> bool {
        self.bools.contains(flag)
    }

    pub fn require(&self, flag: &str) -> Result<&str, CliError> {
        self.get(flag)
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| CliError::Validation(format!("Missing required flag '{flag}'")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiEvalCommand {
    pub subcommand: String,
    pub action: Option<String>,
    pub data_dir: PathBuf,
    pub flags: UiEvalFlags,
}

fn default_fabushi_data_dir() -> PathBuf {
    if let Ok(explicit) = std::env::var("FABUSHI_DATA_DIR")
        .or_else(|_| std::env::var("FABUSHI_HOME"))
        .or_else(|_| std::env::var("OPENBOT_DATA_DIR"))
    {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join(".fabushi")
}

/// Parses `avatar-eval`, `theme-eval`, `ui-probe`, or thin legacy `openbot`/`runtime` aliases.
pub fn parse_ui_eval_args(
    args: &[String],
    mut idx: usize,
    mut opts: GlobalOptions,
    mut help_requested: bool,
) -> Result<ParsedCli, CliError> {
    if idx >= args.len() {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some("ui-probe".into()),
            },
        });
    }

    let subcommand = args[idx].to_ascii_lowercase();
    idx += 1;

    if matches!(subcommand.as_str(), "help" | "-h" | "--help") {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some("ui-probe".into()),
            },
        });
    }

    let mut action: Option<String> = None;
    if !matches!(
        subcommand.as_str(),
        "avatar-eval" | "theme-eval" | "ui-probe"
    ) {
        if let Some(next) = args.get(idx) {
            if !next.starts_with('-') {
                action = Some(next.to_ascii_lowercase());
                idx += 1;
            }
        }
    }

    let mut values = BTreeMap::new();
    let mut bools = BTreeSet::new();
    let mut data_dir = default_fabushi_data_dir();

    const BOOL_FLAGS: &[&str] = &[
        "--reduced-motion",
        "--working-faces",
        "--persist",
        "--json",
        "--text",
        "--compact",
    ];

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "-h" | "--help" => {
                help_requested = true;
                idx += 1;
            }
            "--json" => {
                opts.output_format = Some(OutputFormat::Json);
                idx += 1;
            }
            "--text" => {
                opts.output_format = Some(OutputFormat::Text);
                idx += 1;
            }
            "--compact" => {
                opts.pretty = false;
                idx += 1;
            }
            "--data-dir" => {
                let v = match eq_val {
                    Some(v) => v.to_string(),
                    None => {
                        idx += 1;
                        args.get(idx)
                            .ok_or_else(|| {
                                CliError::Validation("Missing value for '--data-dir'".into())
                            })?
                            .clone()
                    }
                };
                data_dir = PathBuf::from(v);
                idx += 1;
            }
            other if other.starts_with('-') => {
                if BOOL_FLAGS.contains(&other) && eq_val.is_none() {
                    bools.insert(other.to_string());
                    idx += 1;
                } else {
                    let val = match eq_val {
                        Some(v) => v.to_string(),
                        None => {
                            if let Some(next) = args.get(idx + 1) {
                                if !next.starts_with("--") {
                                    idx += 1;
                                    next.clone()
                                } else {
                                    bools.insert(other.to_string());
                                    idx += 1;
                                    continue;
                                }
                            } else {
                                bools.insert(other.to_string());
                                idx += 1;
                                continue;
                            }
                        }
                    };
                    values.insert(other.to_string(), val);
                    idx += 1;
                }
            }
            pos => {
                if action.is_none() {
                    action = Some(pos.to_string());
                } else {
                    values.insert("--arg".to_string(), pos.to_string());
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some(subcommand),
            },
        });
    }

    Ok(ParsedCli {
        options: opts,
        command: CliCommand::UiEval(UiEvalCommand {
            subcommand,
            action,
            data_dir,
            flags: UiEvalFlags { values, bools },
        }),
    })
}

fn map_avatar_err(err: AvatarEvalError) -> CliError {
    if err.is_validation_error() {
        CliError::Validation(err.to_string())
    } else {
        CliError::Execution(err.to_string())
    }
}

fn map_theme_err(err: ThemePaletteError) -> CliError {
    match err {
        ThemePaletteError::Io(io_err) => CliError::Execution(io_err.to_string()),
        other => CliError::Validation(other.to_string()),
    }
}

fn run_avatar_eval(flags: &UiEvalFlags, data_dir: &Path) -> Result<Value, CliError> {
    let hue = flags
        .get("--hue")
        .map(|s| {
            s.parse::<u16>()
                .map_err(|_| CliError::Validation(format!("Invalid avatar hue '{s}'")))
        })
        .transpose()?;
    let t = flags
        .get("--t")
        .map(|s| {
            s.parse::<f64>()
                .map_err(|_| CliError::Validation(format!("Invalid time t '{s}'")))
        })
        .transpose()?;
    let pointer = flags
        .get("--pointer")
        .map(|raw| parse_pointer_pair(raw).map_err(map_avatar_err))
        .transpose()?;
    let pointer_type = flags
        .get("--pointer-type")
        .map(|raw| {
            let _ = parse_pointer_kind(raw).map_err(map_avatar_err)?;
            Ok::<_, CliError>(raw.to_string())
        })
        .transpose()?;
    let cluster_count = flags
        .get("--cluster-count")
        .map(|s| {
            s.parse::<usize>()
                .map_err(|_| CliError::Validation(format!("Invalid cluster count '{s}'")))
        })
        .transpose()?;
    let (normalize_image, normalize_output_path) = match flags.get("--normalize-image") {
        Some(raw) => {
            let out_dir = data_dir.join("normalized-avatars");
            fs::create_dir_all(&out_dir).map_err(|e| {
                CliError::Execution(format!(
                    "Failed to create avatar output directory '{}': {e}. Remediation: check permissions or pass '--data-dir <WRITABLE_DIR>'.",
                    out_dir.display()
                ))
            })?;
            let out_path = out_dir.join(format!("avatar-{}.webp", generate_uuid_v4()));
            (Some(PathBuf::from(raw)), Some(out_path))
        }
        None => (None, None),
    };

    let req = AvatarEvalRequest {
        seed: flags.get("--seed").unwrap_or("fabushi-default").to_string(),
        hue,
        color: flags.get("--color").map(str::to_string),
        style: flags.get("--style").map(str::to_string),
        shape: flags.get("--shape").map(str::to_string),
        mood: flags.get("--mood").map(str::to_string),
        state: flags.get("--state").map(str::to_string),
        expression: flags.get("--expression").map(str::to_string),
        t,
        pointer,
        pointer_type,
        reduced_motion: flags.has("--reduced-motion"),
        working_faces: flags.has("--working-faces"),
        cluster_count,
        normalize_image,
        normalize_output_path,
    };

    let report = evaluate_avatar_spec(&req).map_err(map_avatar_err)?;
    serde_json::to_value(report)
        .map_err(|e| CliError::Execution(format!("Failed to serialize avatar report: {e}")))
}

fn run_theme_eval(flags: &UiEvalFlags, data_dir: &Path) -> Result<Value, CliError> {
    let viewport_width_px = flags
        .get("--viewport-width")
        .map(|s| {
            s.parse::<u32>()
                .map_err(|_| CliError::Validation(format!("Invalid viewport width '{s}'")))
        })
        .transpose()?;
    let viewport_height_px = flags
        .get("--viewport-height")
        .map(|s| {
            s.parse::<u32>()
                .map_err(|_| CliError::Validation(format!("Invalid viewport height '{s}'")))
        })
        .transpose()?;
    let elapsed_sec = flags
        .get("--elapsed-sec")
        .map(|s| {
            s.parse::<f64>()
                .map_err(|_| CliError::Validation(format!("Invalid elapsed_sec '{s}'")))
        })
        .transpose()?;

    let req = ThemeEvalRequest {
        mode: flags.get("--mode").map(str::to_string),
        theme_json: flags.get("--theme-json").map(PathBuf::from),
        themes_dir: flags.get("--themes-dir").map(PathBuf::from),
        data_dir: Some(data_dir.to_path_buf()),
        backdrop: flags.get("--backdrop").map(str::to_string),
        chat_color: flags.get("--chat-color").map(str::to_string),
        reduced_motion: flags.has("--reduced-motion"),
        persist: flags.has("--persist"),
        viewport_width_px,
        viewport_height_px,
        elapsed_sec,
    };

    let report = evaluate_theme_spec(&req).map_err(map_theme_err)?;
    serde_json::to_value(report)
        .map_err(|e| CliError::Execution(format!("Failed to serialize theme report: {e}")))
}

fn run_ui_probe(flags: &UiEvalFlags, data_dir: &Path) -> Result<Value, CliError> {
    let scenario = flags.require("--scenario")?;
    let snapshot = LiveFusionSnapshot::default();
    evaluate_ui_probe(scenario, data_dir, Some(&snapshot)).map_err(|err| match err {
        UiProbeError::Validation(m) => CliError::Validation(m),
        UiProbeError::Forbidden(m) => CliError::Forbidden(m),
        UiProbeError::Execution(m) => CliError::Execution(m),
    })
}

pub async fn execute_ui_eval(
    opts: &GlobalOptions,
    cmd: UiEvalCommand,
) -> Result<CliOutcome, CliError> {
    let data = match cmd.subcommand.as_str() {
        "avatar-eval" => run_avatar_eval(&cmd.flags, &cmd.data_dir)?,
        "theme-eval" => run_theme_eval(&cmd.flags, &cmd.data_dir)?,
        "ui-probe" => run_ui_probe(&cmd.flags, &cmd.data_dir)?,
        legacy => {
            return Err(CliError::Validation(format!(
                "Legacy standalone subcommand '{legacy}' has been unified into 'fabushi' server-backed commands (use 'fabushi harness', 'fabushi bot', 'fabushi worktree', 'fabushi ui-probe', 'fabushi theme-eval', or 'fabushi avatar-eval')."
            )));
        }
    };

    if opts.output_format == Some(OutputFormat::Text) {
        let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string());
        Ok(CliOutcome::ok(text))
    } else {
        let wrapped = ok_envelope(json!({ "command": cmd.subcommand, "result": data, }));
        Ok(CliOutcome::ok(format_json(&wrapped, opts.pretty)?))
    }
}
