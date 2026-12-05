use super::*;

pub(super) fn provider_fallback_paths(
    provider_id: &str,
    names: &[&str],
    home: &Path,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(not(target_os = "windows"))]
    {
        for &name in names {
            out.push(home.join(".local").join("bin").join(name));
        }
        match provider_id {
            "claude" => out.push(home.join(".claude").join("local").join("claude")),
            "opencode" => out.push(home.join(".opencode").join("bin").join("opencode")),
            "grok" => out.push(home.join(".grok").join("bin").join("grok")),
            "kimi" => out.push(home.join(".kimi-code").join("bin").join("kimi")),
            _ => {}
        }
        let mut extra_dirs = vec![
            home.join(".npm-global").join("bin"),
            home.join(".volta").join("bin"),
            home.join(".bun").join("bin"),
            if cfg!(target_os = "macos") {
                home.join("Library").join("pnpm")
            } else {
                home.join(".local").join("share").join("pnpm")
            },
            home.join(".local").join("share").join("mise").join("shims"),
            home.join(".asdf").join("shims"),
            home.join(".cargo").join("bin"),
        ];
        // Also inspect `~/.nvm/versions/node/*/bin` (newest node version first)
        let nvm_versions = home.join(".nvm").join("versions").join("node");
        if let Ok(entries) = fs::read_dir(&nvm_versions) {
            let mut node_dirs: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|e| {
                    let p = e.path().join("bin");
                    p.is_dir()
                        .then(|| (e.file_name().to_string_lossy().to_string(), p))
                })
                .collect();
            node_dirs.sort_by(|a, b| b.0.cmp(&a.0));
            for (_, bin_dir) in node_dirs.into_iter().take(4) {
                extra_dirs.push(bin_dir);
            }
        }
        extra_dirs.push(PathBuf::from("/opt/homebrew/bin"));
        extra_dirs.push(PathBuf::from("/usr/local/bin"));
        extra_dirs.push(PathBuf::from("/usr/bin"));
        for dir in extra_dirs {
            for &name in names {
                out.push(dir.join(name));
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var_os("APPDATA")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let local_appdata = std::env::var_os("LOCALAPPDATA")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        match provider_id {
            "codex" => {
                if let Some(ref la) = local_appdata {
                    out.push(
                        la.join("Programs")
                            .join("OpenAI")
                            .join("Codex")
                            .join("bin")
                            .join("codex.exe"),
                    );
                }
            }
            "claude" => {
                if let Some(ref la) = local_appdata {
                    out.push(
                        la.join("Microsoft")
                            .join("WinGet")
                            .join("Links")
                            .join("claude.exe"),
                    );
                }
            }
            "cursor" => {
                if let Some(ref la) = local_appdata {
                    out.push(la.join("cursor-agent").join("cursor-agent.cmd"));
                }
            }
            "grok" => {
                out.push(home.join(".grok").join("bin").join("grok.exe"));
                if let Some(ref la) = local_appdata {
                    out.push(
                        la.join("Microsoft")
                            .join("WinGet")
                            .join("Links")
                            .join("grok.exe"),
                    );
                }
            }
            "opencode" => {
                out.push(home.join(".opencode").join("bin").join("opencode.exe"));
                if let Some(ref la) = local_appdata {
                    out.push(
                        la.join("Microsoft")
                            .join("WinGet")
                            .join("Links")
                            .join("opencode.exe"),
                    );
                }
            }
            "kimi" => {
                out.push(home.join(".kimi-code").join("bin").join("kimi.exe"));
            }
            _ => {}
        }
        for &name in names {
            if let Some(ref ad) = appdata {
                out.push(ad.join("npm").join(format!("{name}.cmd")));
            }
            out.push(home.join(".local").join("bin").join(format!("{name}.exe")));
            out.push(home.join(".bun").join("bin").join(format!("{name}.exe")));
            out.push(home.join(".bun").join("bin").join(format!("{name}.cmd")));
            if let Some(ref la) = local_appdata {
                out.push(la.join("pnpm").join(format!("{name}.exe")));
                out.push(la.join("pnpm").join(format!("{name}.cmd")));
            }
        }
    }
    out
}

pub(super) fn find_in_system_path(provider_id: &str, names: &[&str]) -> Option<PathBuf> {
    if let Some(override_path) = configured_cli_path_override(provider_id) {
        return Some(override_path);
    }

    let mut search_dirs: Vec<PathBuf> = cached_login_shell_path_dirs();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !search_dirs.contains(&dir) {
                search_dirs.push(dir);
            }
        }
    }

    for dir in &search_dirs {
        for &name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
            #[cfg(target_os = "windows")]
            {
                for ext in ["exe", "cmd", "bat"] {
                    let win_cand = dir.join(format!("{name}.{ext}"));
                    if win_cand.is_file() {
                        return Some(win_cand);
                    }
                }
            }
        }
    }

    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()))
        .map(PathBuf::from);
    if let Some(h) = home {
        for candidate in provider_fallback_paths(provider_id, names, &h) {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolves the best available CLI executable for `provider_id` (own managed copy ->
/// OpenBot managed copy -> `OPENBOT_<PROVIDER>_PATH` -> login shell PATH -> OS fallback paths).
pub fn find_provider_cli_executable(data_dir: &Path, provider_id: &str) -> Option<PathBuf> {
    let id = provider_id.trim().to_ascii_lowercase();
    let target = RuntimeDownloadTarget::current();
    let spec = target.and_then(|t| resolve_managed_runtime_spec(&id, t));
    let expected_exec = spec
        .as_ref()
        .map(|s| s.executable_name.as_str())
        .unwrap_or(id.as_str());

    if let Some(override_path) = configured_cli_path_override(&id) {
        return Some(override_path);
    }

    let own_root = managed_runtimes_root(data_dir);
    if let Some((exec, _, _)) =
        target.and_then(|t| find_managed_install_in_root(&own_root, &id, t, expected_exec))
    {
        return Some(exec);
    }

    if let Some((exec, _, _)) = target.and_then(|t| {
        external_openbot_runtime_roots()
            .into_iter()
            .find_map(|root| find_managed_install_in_root(&root, &id, t, expected_exec))
    }) {
        return Some(exec);
    }

    find_in_system_path(&id, cli_binary_candidates(&id))
}

pub(super) fn probe_cli_version_sync(exec: &Path) -> Option<String> {
    let output = run_command_with_timeout(exec, &["--version"], Duration::from_secs(4))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    parse_cli_version_output(&combined)
}

pub(super) fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            if let Ok(entries) = fs::read_dir(&cur) {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        }
    }
    total
}

/// Probes a single provider's runtime installation status (managed copy, OpenBot copy, or system PATH).
pub fn probe_provider_runtime(data_dir: &Path, provider_id: &str) -> ProviderRuntimeProbeState {
    let id = provider_id.trim().to_ascii_lowercase();
    let requires_download = is_managed_runtime_provider(&id);
    let target = RuntimeDownloadTarget::current();
    let spec = target.and_then(|t| resolve_managed_runtime_spec(&id, t));
    let locked_version = spec.as_ref().map(|s| s.version.clone());
    let download_bytes = spec.as_ref().map(|s| s.download_bytes).unwrap_or(0);

    if !requires_download {
        return ProviderRuntimeProbeState {
            provider_id: id,
            requires_download: false,
            phase: RuntimeInstallPhase::Ready,
            installed_version: None,
            locked_version: None,
            available_version: None,
            has_update: false,
            executable_path: None,
            is_managed_copy: false,
            managed_size_bytes: 0,
            download_bytes: 0,
            progress_percent: 100,
            downloaded_bytes: 0,
            error: None,
        };
    }

    let expected_exec = spec
        .as_ref()
        .map(|s| s.executable_name.as_str())
        .unwrap_or(id.as_str());

    // 1. Check our own managed runtime copy under `<data_dir>/provider-runtimes/<id>`
    let own_root = managed_runtimes_root(data_dir);
    let own_hit =
        target.and_then(|t| find_managed_install_in_root(&own_root, &id, t, expected_exec));

    // 2. Check existing OpenBot managed copy (reuse without re-downloading)
    let openbot_hit = if own_hit.is_none() {
        target.and_then(|t| {
            external_openbot_runtime_roots()
                .into_iter()
                .find_map(|root| find_managed_install_in_root(&root, &id, t, expected_exec))
        })
    } else {
        None
    };

    // 3. Check system PATH (including login shell PATH and full OpenBot fallback locations)
    let sys_hit = if own_hit.is_none() && openbot_hit.is_none() {
        find_in_system_path(&id, cli_binary_candidates(&id))
    } else {
        None
    };

    let (exec_path, mut version, is_managed_copy, managed_size_bytes) =
        if let Some((exec, ver, install_dir)) = own_hit {
            let sz = dir_size_bytes(&install_dir);
            (Some(exec), ver, true, sz)
        } else if let Some((exec, ver, _install_dir)) = openbot_hit {
            (Some(exec), ver, false, 0)
        } else if let Some(exec) = sys_hit {
            (Some(exec), None, false, 0)
        } else {
            (None, None, false, 0)
        };

    if version.is_none() {
        if let Some(ref exec) = exec_path {
            version = probe_cli_version_sync(exec);
        }
    }

    let phase = if exec_path.is_some() {
        RuntimeInstallPhase::Ready
    } else {
        RuntimeInstallPhase::NotInstalled
    };

    let has_update = match (version.as_deref(), locked_version.as_deref()) {
        (Some(inst), Some(locked)) => is_older_version(inst, locked),
        _ => false,
    };
    let available_version = if has_update {
        locked_version.clone()
    } else {
        None
    };

    ProviderRuntimeProbeState {
        provider_id: id,
        requires_download: true,
        phase,
        installed_version: version,
        locked_version,
        available_version,
        has_update,
        executable_path: exec_path,
        is_managed_copy,
        managed_size_bytes,
        download_bytes,
        progress_percent: if phase == RuntimeInstallPhase::Ready {
            100
        } else {
            0
        },
        downloaded_bytes: 0,
        error: None,
    }
}

/// Probes all 13 managed OpenBot runtime providers in a single pass.
pub fn probe_all_provider_runtimes(data_dir: &Path) -> BTreeMap<String, ProviderRuntimeProbeState> {
    let mut out = BTreeMap::new();
    for &id in MANAGED_RUNTIME_PROVIDER_IDS {
        out.insert(id.to_string(), probe_provider_runtime(data_dir, id));
    }
    out
}

pub(super) fn validate_safe_relative_path(rel: &Path) -> Result<(), String> {
    if rel.is_absolute() {
        return Err(format!("Unsafe absolute archive path: {}", rel.display()));
    }
    for comp in rel.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("Unsafe archive traversal path: {}", rel.display()));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(())
}

pub(super) fn extract_tar_gz_safe(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file =
        File::open(archive_path).map_err(|e| format!("Failed to open tar.gz archive: {e}"))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);
    let entries = archive
        .entries()
        .map_err(|e| format!("Failed reading tar.gz entries: {e}"))?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("Corrupt tar.gz entry: {e}"))?;
        let rel = entry
            .path()
            .map_err(|e| format!("Invalid tar.gz entry path: {e}"))?
            .into_owned();
        validate_safe_relative_path(&rel)?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            // Validate symlink targets stay inside archive root
            if let Ok(Some(link_target)) = entry.link_name() {
                if link_target.is_absolute() {
                    return Err(format!(
                        "Unsafe absolute symlink in archive: {}",
                        link_target.display()
                    ));
                }
            }
        }
        let target = dest_dir.join(&rel);
        if entry_type.is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("mkdir failed: {e}"))?;
        } else if entry_type.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("mkdir parent failed: {e}"))?;
            }
            entry
                .unpack(&target)
                .map_err(|e| format!("Failed unpacking {}: {e}", rel.display()))?;
        }
    }
    Ok(())
}

pub(super) fn extract_zip_safe(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = File::open(archive_path).map_err(|e| format!("Failed to open zip archive: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Failed reading zip archive: {e}"))?;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Corrupt zip entry #{i}: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err("Unsafe zip entry path traversal detected".to_string());
        };
        validate_safe_relative_path(&rel)?;
        let target = dest_dir.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("mkdir failed: {e}"))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("mkdir parent failed: {e}"))?;
            }
            let mut out = File::create(&target).map_err(|e| format!("create file failed: {e}"))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|e| format!("Failed extracting {}: {e}", rel.display()))?;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
            }
        }
    }
    Ok(())
}

pub(super) fn ensure_executable_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o755);
            let _ = fs::set_permissions(path, perms);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

pub(super) fn stage_downloaded_artifact(
    downloaded_file: &Path,
    staging_dir: &Path,
    spec: &ManagedRuntimeSpec,
) -> Result<PathBuf, String> {
    fs::create_dir_all(staging_dir).map_err(|e| format!("Failed creating staging dir: {e}"))?;
    match spec.archive_format {
        RuntimeArchiveFormat::DirectBinary => {
            let bin_dir = staging_dir.join("bin");
            fs::create_dir_all(&bin_dir).map_err(|e| format!("Failed creating bin dir: {e}"))?;
            let dest = bin_dir.join(&spec.executable_name);
            fs::copy(downloaded_file, &dest).map_err(|e| format!("Failed staging binary: {e}"))?;
            ensure_executable_permissions(&dest);
            Ok(dest)
        }
        RuntimeArchiveFormat::TarGz => {
            extract_tar_gz_safe(downloaded_file, staging_dir)?;
            locate_and_normalize_staged_executable(staging_dir, spec)
        }
        RuntimeArchiveFormat::Zip => {
            extract_zip_safe(downloaded_file, staging_dir)?;
            locate_and_normalize_staged_executable(staging_dir, spec)
        }
    }
}

pub(super) fn locate_and_normalize_staged_executable(
    staging_dir: &Path,
    spec: &ManagedRuntimeSpec,
) -> Result<PathBuf, String> {
    // Promote archive root hints (`dist-package`, `kimi`, `package`) into standard `bin/` layout.
    if let Some(ref hint) = spec.archive_root_hint {
        let hint_dir = staging_dir.join(hint);
        if hint_dir.is_dir() {
            if hint == "package" {
                let pkg_exec = hint_dir
                    .join("bin")
                    .join(&spec.executable_name)
                    .is_file()
                    .then(|| hint_dir.join("bin").join(&spec.executable_name))
                    .or_else(|| {
                        let direct = hint_dir.join(&spec.executable_name);
                        direct.is_file().then_some(direct)
                    });
                if let Some(src_exec) = pkg_exec {
                    let bin_dir = staging_dir.join("bin");
                    fs::create_dir_all(&bin_dir)
                        .map_err(|e| format!("Failed creating bin dir: {e}"))?;
                    let dst = bin_dir.join(&spec.executable_name);
                    fs::copy(&src_exec, &dst)
                        .map_err(|e| format!("Failed copying package binary: {e}"))?;
                    ensure_executable_permissions(&dst);
                    return Ok(dst);
                }
            } else {
                let bin_dir = staging_dir.join("bin");
                if !bin_dir.exists() {
                    let _ = fs::rename(&hint_dir, &bin_dir);
                }
            }
        }
    }

    if let Some(found) = find_executable_in_dir(staging_dir, &spec.executable_name) {
        ensure_executable_permissions(&found);
        return Ok(found);
    }

    // Recursive fallback search for executable filename inside staging_dir.
    let mut stack = vec![staging_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n == spec.executable_name)
            {
                let bin_dir = staging_dir.join("bin");
                let _ = fs::create_dir_all(&bin_dir);
                let dst = bin_dir.join(&spec.executable_name);
                if p != dst {
                    let _ = fs::copy(&p, &dst);
                }
                ensure_executable_permissions(&dst);
                return Ok(dst);
            } else if p.is_dir() {
                stack.push(p);
            }
        }
    }

    Err(format!(
        "Downloaded {} archive did not contain expected executable '{}'",
        spec.provider_id, spec.executable_name
    ))
}

pub(super) fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("Failed opening file for sha256: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("Failed reading file for sha256: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(super) fn parse_npm_sha512_hex(integrity: &str) -> Option<String> {
    let b64 = integrity.trim().strip_prefix("sha512-")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    (bytes.len() == 64).then(|| hex::encode(bytes))
}

pub(super) fn is_semver_triplet(s: &str) -> bool {
    let parts: Vec<&str> = s.trim().split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) async fn fetch_json_with_ua(
    http: &reqwest::Client,
    url: &str,
    extra_accept: Option<&str>,
) -> Option<serde_json::Value> {
    let mut req = http
        .get(url)
        .header(reqwest::header::USER_AGENT, "Fabushi-runtime-installer");
    if let Some(acc) = extra_accept {
        req = req.header(reqwest::header::ACCEPT, acc);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<serde_json::Value>().await.ok()
}

pub(super) async fn fetch_npm_artifact_spec(
    http: &reqwest::Client,
    registry: &str,
    package_name: &str,
    version_tag: &str,
    pinned: &ManagedRuntimeSpec,
    display_version_override: Option<String>,
) -> Option<ManagedRuntimeSpec> {
    let manifest_url = format!(
        "{}/{}/{}",
        registry.trim_end_matches('/'),
        package_name,
        version_tag
    );
    let manifest = fetch_json_with_ua(http, &manifest_url, None).await?;
    let pkg_version = manifest
        .get("version")
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    if !is_semver_triplet(&pkg_version) {
        return None;
    }
    let dist = manifest.get("dist")?.as_object()?;
    let tarball = dist
        .get("tarball")
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    let expected_prefix = format!("{}/{}/-/", registry.trim_end_matches('/'), package_name);
    if !tarball.starts_with(&expected_prefix) {
        return None;
    }
    let sha512 = dist
        .get("integrity")
        .and_then(|v| v.as_str())
        .and_then(parse_npm_sha512_hex)?;
    let mut spec = pinned.clone();
    spec.version = display_version_override.unwrap_or(pkg_version);
    spec.download_url = tarball;
    spec.sha256 = None;
    spec.sha512 = Some(sha512);
    Some(spec)
}

pub(super) async fn fetch_github_release_spec(
    http: &reqwest::Client,
    repo_slug: &str,
    tag_prefix: &str,
    asset_name_fn: impl FnOnce(&str) -> String,
    pinned: &ManagedRuntimeSpec,
) -> Option<ManagedRuntimeSpec> {
    let url = format!("https://api.github.com/repos/{repo_slug}/releases/latest");
    let release = fetch_json_with_ua(http, &url, Some("application/vnd.github+json")).await?;
    let tag = release.get("tag_name").and_then(|v| v.as_str())?.trim();
    let version = tag.strip_prefix(tag_prefix)?;
    if !is_semver_triplet(version) {
        return None;
    }
    let asset_name = asset_name_fn(version);
    let assets = release.get("assets")?.as_array()?;
    let asset = assets
        .iter()
        .find(|entry| entry.get("name").and_then(|v| v.as_str()) == Some(asset_name.as_str()))?;
    let digest_str = asset.get("digest").and_then(|v| v.as_str())?;
    let sha256 = digest_str
        .strip_prefix("sha256:")?
        .trim()
        .to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let size = asset
        .get("size")
        .and_then(|v| v.as_u64())
        .filter(|&s| s > 0)?;
    let mut spec = pinned.clone();
    spec.version = version.to_string();
    spec.download_url =
        format!("https://github.com/{repo_slug}/releases/download/{tag}/{asset_name}");
    spec.sha256 = Some(sha256);
    spec.sha512 = None;
    spec.download_bytes = size;
    Some(spec)
}
