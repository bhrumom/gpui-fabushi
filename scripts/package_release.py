#!/usr/bin/env python3
"""
scripts/package_release.py
Automated release packager for Fabushi (Fabushi Desktop Client).

Generates in dist/:
1. bin/gpui_telegram_desktop (standalone executable)
2. Fabushi.app (primary macOS application bundle with Info.plist, PkgInfo, AppIcon.icns)
3. Fabushi.app (compatibility bundle mirror for existing CI/evidence scripts)
4. Fabushi-{version}-macos-{arch}.zip (auto-update self-replacement archive)
5. Fabushi-{version}-macos-{arch}.dmg (drag-to-Applications disk image, on macOS)
6. Fabushi-{version}-macos-{arch}.pkg (click-to-install macOS installer, on macOS)
7. latest-mac.json (in-app auto-updater manifest for bhrumom/gpui-fabushi GitHub Releases)
8. gpui_telegram_desktop-v{version}-macos-{arch}.tar.gz + universal_or_arm64 alias
9. SHA256SUMS & RELEASE_NOTES.md

Enforces:
- AGENTS.md build hygiene via scripts/clean_build_garbage.py
"""

from __future__ import annotations

import os
import re
import sys
import time
import json
import shutil
import hashlib
import plistlib
import tarfile
import zipfile
import subprocess
import argparse
import platform
import tempfile
import base64
from pathlib import Path
from datetime import datetime, timezone

GITHUB_REPO = "bhrumom/gpui-fabushi"

# Styled macOS drag-to-Applications DMG window & icon geometry (1x Finder points)
DMG_WINDOW_ORIGIN = (380, 300)
DMG_WINDOW_SIZE = (600, 448)
DMG_ICON_SIZE = 118
DMG_TEXT_SIZE = 13
DMG_GRID_SPACING = 54  # Must remain < 100 or macOS Finder ignores saved .DS_Store icon view settings
DMG_APP_ICON_POS = (168, 196)
DMG_APPLICATIONS_ICON_POS = (432, 196)


def log(msg: str):
    print(f"[package_release] {msg}", flush=True)


def is_prerelease_version(version: str) -> bool:
    return "-" in version.strip()


def resolve_channel_identity(
    version: str,
    explicit_app_name: str | None = None,
    explicit_bundle_id: str | None = None,
) -> tuple[str, str, bool]:
    is_beta = is_prerelease_version(version)
    app_name = explicit_app_name or ("Fabushi Beta" if is_beta else "Fabushi")
    bundle_id = explicit_bundle_id or ("com.ombhrum.fabushi.beta" if is_beta else "com.ombhrum.fabushi")
    return app_name, bundle_id, is_beta


def artifact_prefix_for_app(app_name: str) -> str:
    if app_name in ("Fabushi", "Fabushi Beta"):
        return "Fabushi"
    return app_name.replace(" ", "-")


def parse_args():
    parser = argparse.ArgumentParser(description="Package Fabushi Desktop release.")
    parser.add_argument(
        "--repo-root",
        type=str,
        default=None,
        help="Path to repo root (defaults to parent of scripts/)",
    )
    parser.add_argument(
        "--target-dir",
        type=str,
        default=None,
        help="Path to Cargo target directory (defaults to <repo_root>/target)",
    )
    parser.add_argument(
        "--dist-dir",
        type=str,
        default=None,
        help="Output distribution directory (defaults to <repo_root>/dist)",
    )
    parser.add_argument(
        "--version",
        type=str,
        default=None,
        help="Release version string (defaults to workspace version in Cargo.toml)",
    )
    parser.add_argument(
        "--app-name",
        type=str,
        default=None,
        help="Name of primary macOS Application Bundle (defaults to 'Fabushi Beta' for prerelease, else 'Fabushi')",
    )
    parser.add_argument(
        "--bundle-id",
        type=str,
        default=None,
        help="CFBundleIdentifier for macOS Application Bundle (defaults to 'com.ombhrum.fabushi.beta' for prerelease, else 'com.ombhrum.fabushi')",
    )
    parser.add_argument(
        "--binary-name",
        type=str,
        default="gpui_telegram_desktop",
        help="Binary name (defaults to 'gpui_telegram_desktop')",
    )
    parser.add_argument(
        "--skip-clean",
        action="store_true",
        help="Skip executing clean_build_garbage.py",
    )
    parser.add_argument(
        "--build-if-missing",
        action="store_true",
        help="Attempt cargo build --release --bin gpui_telegram_desktop if binary not found",
    )
    parser.add_argument(
        "--install-to-applications",
        action="store_true",
        help="Install the built Fabushi.app into /Applications and register with LaunchServices & Spotlight",
    )
    parser.add_argument(
        "--sign-identity",
        type=str,
        default=os.environ.get("MACOS_CODESIGN_IDENTITY", "").strip() or None,
        help="Developer ID Application signing identity (defaults to $MACOS_CODESIGN_IDENTITY)",
    )
    parser.add_argument(
        "--installer-sign-identity",
        type=str,
        default=os.environ.get("MACOS_INSTALLER_IDENTITY", "").strip() or None,
        help="Developer ID Installer signing identity for .pkg (defaults to $MACOS_INSTALLER_IDENTITY)",
    )
    parser.add_argument(
        "--entitlements",
        type=str,
        default=os.environ.get("MACOS_ENTITLEMENTS", "").strip() or None,
        help="Path to entitlements plist for hardened runtime signing",
    )
    parser.add_argument(
        "--notarize",
        action="store_true",
        default=os.environ.get("APPLE_NOTARIZE", "").strip().lower() in ("1", "true", "yes"),
        help="Submit signed macOS artifacts to Apple notarytool and staple tickets",
    )
    parser.add_argument(
        "--dmgbuild",
        type=str,
        default=os.environ.get("DMGBUILD_BIN", "").strip() or None,
        help="Path to dmgbuild executable for styled drag-to-Applications macOS DMGs (defaults to $DMGBUILD_BIN or PATH)",
    )
    parser.add_argument(
        "--require-styled-dmg",
        action="store_true",
        default=os.environ.get("REQUIRE_STYLED_DMG", "").strip().lower() in ("1", "true", "yes"),
        help="Fail instead of falling back to plain hdiutil if dmgbuild or DMG background artwork is missing",
    )
    return parser.parse_args()


def resolve_repo_root(hint_path: str = None) -> Path:
    if hint_path:
        root = Path(hint_path).resolve()
    else:
        root = Path(__file__).resolve().parent.parent
    if not (root / "Cargo.toml").exists():
        raise FileNotFoundError(f"Cargo.toml not found at repo root: {root}")
    return root


def extract_version_from_cargo(repo_root: Path) -> str:
    cargo_path = repo_root / "Cargo.toml"
    with open(cargo_path, "r", encoding="utf-8") as f:
        in_workspace_package = False
        for line in f:
            line = line.strip()
            if line.startswith("[workspace.package]"):
                in_workspace_package = True
                continue
            if in_workspace_package:
                if line.startswith("["):
                    in_workspace_package = False
                    continue
                if line.startswith("version"):
                    parts = line.split("=", 1)
                    if len(parts) == 2:
                        return parts[1].strip().strip('"').strip("'")
    return "0.1.0"


def version_token_present(output: str, expected_version: str) -> bool:
    pattern = rf"(?<![0-9A-Za-z._-])v?{re.escape(expected_version)}(?![0-9A-Za-z._-])"
    return re.search(pattern, output) is not None


def is_binary_runnable_on_host(bin_path: Path) -> bool:
    if not bin_path.is_file():
        return False
    try:
        magic = bin_path.read_bytes()[:4]
    except OSError:
        return False
    if magic.startswith(b"#!"):
        return True
    host = platform.system()
    if host == "Darwin":
        return magic in (
            b"\xfe\xed\xfa\xce",
            b"\xce\xfa\xed\xfe",
            b"\xfe\xed\xfa\xcf",
            b"\xcf\xfa\xed\xfe",
            b"\xca\xfe\xba\xbe",
            b"\xbe\xba\xfe\xca",
            b"\xca\xfe\xba\xbf",
            b"\xbf\xba\xfe\xca",
        )
    if host == "Linux":
        return magic == b"\x7fELF"
    if host == "Windows":
        return magic[:2] == b"MZ"
    return False


def verify_compiled_binary_version(bin_path: Path, expected_version: str) -> None:
    if not is_binary_runnable_on_host(bin_path):
        log(f"Skipping --version probe for cross-platform binary: {bin_path.name}")
        return
    res = subprocess.run(
        [str(bin_path), "--version"],
        capture_output=True,
        text=True,
        timeout=15,
        check=True,
    )
    combined = f"{res.stdout}\n{res.stderr}".strip()
    if not version_token_present(combined, expected_version):
        raise RuntimeError(
            f"Compiled binary {bin_path} reported {combined!r}, which does not match "
            f"expected release version {expected_version!r}. Rebuild after bumping Cargo.toml "
            "so installed updates never report a stale version or trigger an update loop."
        )
    first_line = combined.splitlines()[0] if combined else expected_version
    log(f"Verified binary version parity ({bin_path.name}): {first_line}")


def get_git_commit(repo_root: Path) -> str:
    try:
        res = subprocess.run(
            ["git", "rev-parse", "--short", "HEAD"],
            cwd=str(repo_root),
            capture_output=True,
            text=True,
            check=True,
        )
        return res.stdout.strip()
    except Exception:
        return "unknown"


def run_clean_hygiene(repo_root: Path):
    cleaner = repo_root / "scripts" / "clean_build_garbage.py"
    if cleaner.exists():
        log("Executing AGENTS.md build hygiene cleaner...")
        res = subprocess.run([sys.executable, str(cleaner)], cwd=str(repo_root))
        if res.returncode != 0:
            log(f"WARNING: clean_build_garbage.py exited with code {res.returncode}")
    else:
        log("scripts/clean_build_garbage.py not found, skipping hygiene clean.")


def generate_icns(repo_root: Path, output_icns: Path, is_beta: bool = False) -> bool:
    """Installs prebuilt AppIcon.icns if present, else generates ICNS from PNG via sips/iconutil."""
    assets_root = repo_root / "crates" / "fabushi_desktop" / "assets"
    if is_beta:
        prebuilt_candidates = [assets_root / "AppIcon-Beta.icns"]
    else:
        prebuilt_candidates = [assets_root / "AppIcon.icns"]
    for cand in prebuilt_candidates:
        if cand.is_file():
            output_icns.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(cand, output_icns)
            os.chmod(output_icns, 0o644)
            log(f"Copied prebuilt ICNS to {output_icns} ({output_icns.stat().st_size} bytes)")
            return True

    src_candidates = (
        [
            assets_root / "AppIcon-Beta-512.png",
            assets_root / "AppIcon-512.png",
        ]
        if is_beta
        else [
            assets_root / "AppIcon-512.png",
            assets_root / "icons" / "AppIcon-512.png",
            assets_root / "app_icon.png",
            repo_root / "inherited" / "fabushi-backend" / "fabushi" / "web" / "icons" / "Icon-512.png",
            repo_root / "inherited" / "fabushi-backend" / "fabushi" / "web" / "favicon.png",
        ]
    )
    src_icon = next((c for c in src_candidates if c.exists()), None)
    if not src_icon:
        log("No source icon found, skipping AppIcon.icns generation.")
        return False

    sips_bin = shutil.which("sips")
    iconutil_bin = shutil.which("iconutil")
    if not (sips_bin and iconutil_bin):
        log("sips or iconutil not available on this platform, skipping ICNS generation.")
        return False

    temp_iconset = Path(tempfile.mkdtemp(suffix=".iconset"))
    try:
        icon_specs = [
            ("icon_16x16.png", 16),
            ("icon_16x16@2x.png", 32),
            ("icon_32x32.png", 32),
            ("icon_32x32@2x.png", 64),
            ("icon_128x128.png", 128),
            ("icon_128x128@2x.png", 256),
            ("icon_256x256.png", 256),
            ("icon_256x256@2x.png", 512),
            ("icon_512x512.png", 512),
            ("icon_512x512@2x.png", 1024),
        ]
        for name, sz in icon_specs:
            dest_png = temp_iconset / name
            subprocess.run(
                [sips_bin, "-z", str(sz), str(sz), str(src_icon), "--out", str(dest_png)],
                check=True,
                capture_output=True,
            )

        output_icns.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            [iconutil_bin, "--convert", "icns", "--output", str(output_icns), str(temp_iconset)],
            check=True,
            capture_output=True,
        )
        log(f"Generated multi-resolution ICNS at {output_icns} ({output_icns.stat().st_size} bytes)")
        return True
    except Exception as e:
        log(f"WARNING: ICNS generation failed: {e}")
        return False
    finally:
        shutil.rmtree(temp_iconset, ignore_errors=True)


def run_signing_cmd_with_retry(
    cmd: list[str],
    env: dict[str, str] | None = None,
    capture_output: bool = False,
    max_attempts: int = 6,
) -> None:
    """Retries Apple codesign/productbuild timestamp operations on transient TSA failures."""
    for attempt in range(1, max_attempts + 1):
        res = subprocess.run(cmd, env=env, capture_output=True, text=True)
        if res.returncode == 0:
            if not capture_output:
                if res.stdout:
                    print(res.stdout, end="")
                if res.stderr:
                    print(res.stderr, end="", file=sys.stderr)
            return
        err_text = (res.stderr or res.stdout or "").strip()
        if attempt == max_attempts:
            log(f"ERROR: signing command failed after {max_attempts} attempts: {' '.join(cmd)}\n{err_text}")
            raise subprocess.CalledProcessError(res.returncode, cmd, output=res.stdout, stderr=res.stderr)
        delay = attempt * 5
        log(f"Signing command failed (attempt {attempt}/{max_attempts}, retrying in {delay}s): {err_text}")
        time.sleep(delay)


def detect_preferred_local_sign_identity() -> str | None:
    """Detects a stable local macOS code-signing identity so TCC permissions survive rebuilds."""
    if platform.system() != "Darwin" or not shutil.which("security"):
        return None
    try:
        res = subprocess.run(
            ["security", "find-identity", "-v", "-p", "codesigning"],
            capture_output=True,
            text=True,
            check=False,
        )
        if res.returncode != 0:
            return None
        identities: list[str] = []
        for line in res.stdout.splitlines():
            line = line.strip()
            if '"' in line:
                first = line.find('"')
                last = line.rfind('"')
                if last > first:
                    identities.append(line[first + 1 : last])
        for prefix in ("Developer ID Application:", "Apple Development:", "Fabushi Local Dev"):
            for ident in identities:
                if ident.startswith(prefix):
                    return ident
    except Exception:
        return None
    return None


def codesign_bundle(
    app_dir: Path,
    sign_identity: str | None = None,
    entitlements: Path | None = None,
):
    if platform.system() != "Darwin":
        return
    if shutil.which("xattr"):
        subprocess.run(["xattr", "-cr", str(app_dir)], check=False, capture_output=True)
    if not shutil.which("codesign"):
        return

    if sign_identity:
        is_dev_id = "Developer ID Application" in sign_identity
        for subdir in ("MacOS", "Helpers"):
            bin_dir = app_dir / "Contents" / subdir
            if bin_dir.is_dir():
                for bin_item in sorted(bin_dir.iterdir()):
                    if bin_item.is_file() and os.access(bin_item, os.X_OK):
                        cmd = ["codesign", "--force"]
                        if is_dev_id:
                            cmd.extend(["--options", "runtime", "--timestamp"])
                        cmd.extend(["--sign", sign_identity])
                        if entitlements and entitlements.is_file():
                            cmd.extend(["--entitlements", str(entitlements)])
                        cmd.append(str(bin_item))
                        run_signing_cmd_with_retry(cmd)

        bundle_cmd = ["codesign", "--force"]
        if is_dev_id:
            bundle_cmd.extend(["--options", "runtime", "--timestamp"])
        bundle_cmd.extend(["--sign", sign_identity])
        if entitlements and entitlements.is_file():
            bundle_cmd.extend(["--entitlements", str(entitlements)])
        bundle_cmd.append(str(app_dir))
        run_signing_cmd_with_retry(bundle_cmd)
        subprocess.run(
            ["codesign", "--verify", "--deep", "--strict", "--verbose=2", str(app_dir)],
            check=True,
        )
        log(f"Signed & verified {app_dir.name} ({sign_identity})")
    else:
        try:
            helpers_dir = app_dir / "Contents" / "Helpers"
            if helpers_dir.is_dir():
                for helper_item in sorted(helpers_dir.iterdir()):
                    if helper_item.is_file() and os.access(helper_item, os.X_OK):
                        subprocess.run(
                            ["codesign", "--force", "--sign", "-", str(helper_item)],
                            check=True,
                            capture_output=True,
                        )
            subprocess.run(
                ["codesign", "--force", "--deep", "--sign", "-", str(app_dir)],
                check=True,
                capture_output=True,
            )
            log(f"Applied ad-hoc codesignature to {app_dir.name}")
        except Exception as e:
            log(f"WARNING: codesign ad-hoc failed for {app_dir.name}: {e}")


def resolve_notarytool_args(work_dir: Path) -> list[str]:
    apple_id = os.environ.get("APPLE_ID", "").strip()
    apple_team_id = (
        os.environ.get("APPLE_TEAM_ID", "").strip()
        or os.environ.get("APPLE_TEAM_ID_RESOLVED", "").strip()
    )
    apple_password = os.environ.get("APPLE_APP_SPECIFIC_PASSWORD", "").strip()

    api_key_id = os.environ.get("APP_STORE_CONNECT_API_KEY_ID", "").strip()
    api_issuer_id = os.environ.get("APP_STORE_CONNECT_API_ISSUER_ID", "").strip()
    api_key_b64 = os.environ.get("APP_STORE_CONNECT_API_KEY_BASE64", "").strip()

    if api_key_id and api_issuer_id and api_key_b64:
        key_path = work_dir / f"AuthKey_{api_key_id}.p8"
        key_bytes = base64.b64decode(api_key_b64)
        key_path.write_bytes(key_bytes)
        os.chmod(key_path, 0o600)
        return ["--key", str(key_path), "--key-id", api_key_id, "--issuer", api_issuer_id]

    if apple_id and apple_team_id and apple_password:
        return ["--apple-id", apple_id, "--team-id", apple_team_id, "--password", apple_password]

    raise RuntimeError(
        "Apple notarization requested but credentials are missing. "
        "Configure APP_STORE_CONNECT_API_KEY_ID/ISSUER_ID/BASE64 or APPLE_ID/APPLE_TEAM_ID/APPLE_APP_SPECIFIC_PASSWORD."
    )


def notarize_and_staple_target(target_path: Path, is_app_bundle: bool = False):
    """Submits a .app (via temporary ditto zip), .dmg, or .pkg to Apple notarytool and staples the ticket."""
    if platform.system() != "Darwin":
        return

    work_dir = Path(tempfile.mkdtemp(prefix="fabushi-notary-"))
    try:
        auth_args = resolve_notarytool_args(work_dir)
        submit_file = target_path
        if is_app_bundle:
            submit_file = work_dir / f"{target_path.stem}.zip"
            subprocess.run(
                [
                    "ditto",
                    "-c",
                    "-k",
                    "--sequesterRsrc",
                    "--keepParent",
                    str(target_path),
                    str(submit_file),
                ],
                check=True,
            )

        log(f"Submitting {submit_file.name} to Apple notarytool...")
        res = subprocess.run(
            [
                "xcrun",
                "notarytool",
                "submit",
                str(submit_file),
                *auth_args,
                "--wait",
                "--output-format",
                "json",
            ],
            capture_output=True,
            text=True,
        )
        if res.returncode != 0:
            log(f"ERROR: notarytool submit failed for {target_path.name}:\n{res.stdout}\n{res.stderr}")
            raise RuntimeError(f"notarytool submit failed for {target_path.name}")

        payload = json.loads(res.stdout)
        status = payload.get("status")
        submission_id = payload.get("id", "unknown")
        log(f"notarytool result for {target_path.name}: status={status} id={submission_id}")
        if status != "Accepted":
            log_res = subprocess.run(
                ["xcrun", "notarytool", "log", submission_id, *auth_args],
                capture_output=True,
                text=True,
            )
            log(f"notarytool rejection log:\n{log_res.stdout}\n{log_res.stderr}")
            raise RuntimeError(f"Apple notarization rejected {target_path.name}: {payload}")

        subprocess.run(["xcrun", "stapler", "staple", "-v", str(target_path)], check=True)
        subprocess.run(["xcrun", "stapler", "validate", "-v", str(target_path)], check=True)
        log(f"Stapled & validated Apple notarization ticket on {target_path.name}")
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)


def build_macos_app_bundle(
    repo_root: Path,
    dist_dir: Path,
    source_bin: Path,
    binary_name: str,
    app_name: str,
    bundle_id: str,
    version: str,
    sign_identity: str | None = None,
    entitlements: Path | None = None,
    helper_bins: list[Path] | None = None,
) -> Path:
    app_dir = dist_dir / f"{app_name}.app"
    contents_dir = app_dir / "Contents"
    macos_dir = contents_dir / "MacOS"
    helpers_dir = contents_dir / "Helpers"
    resources_dir = contents_dir / "Resources"

    if app_dir.exists():
        shutil.rmtree(app_dir)

    macos_dir.mkdir(parents=True, exist_ok=True)
    helpers_dir.mkdir(parents=True, exist_ok=True)
    resources_dir.mkdir(parents=True, exist_ok=True)

    # 1. Copy primary executable binary
    dest_bin = macos_dir / binary_name
    shutil.copy2(source_bin, dest_bin)
    os.chmod(dest_bin, 0o755)
    # Gate 6.7 packaged_accepted artifacts still name the compatibility binary
    # dist/Fabushi.app/Contents/MacOS/fabushi_desktop. Keep that anchor beside
    # the historical gpui_telegram_desktop executable.
    if binary_name != "fabushi_desktop":
        compat_bin = macos_dir / "fabushi_desktop"
        shutil.copy2(source_bin, compat_bin)
        os.chmod(compat_bin, 0o755)

    # 1b. Copy CLI & daemon helper binaries into Contents/Helpers/
    for helper_bin in helper_bins or []:
        if helper_bin.is_file():
            dest_helper = helpers_dir / helper_bin.name
            shutil.copy2(helper_bin, dest_helper)
            os.chmod(dest_helper, 0o755)
            log(f"Bundled helper binary: {dest_helper} ({dest_helper.stat().st_size} bytes)")

    # 2. Write Info.plist
    is_beta = is_prerelease_version(version) or bundle_id.endswith(".beta")
    url_schemes = (
        ["fabushi-beta", "com.ombhrum.fabushi.beta"]
        if is_beta
        else ["fabushi", "com.ombhrum.fabushi", "gpui-telegram"]
    )
    url_schemes_xml = "\n".join(f"                <string>{s}</string>" for s in url_schemes)
    info_plist = contents_dir / "Info.plist"
    plist_content = f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>{app_name}</string>
    <key>CFBundleDisplayName</key>
    <string>{app_name}</string>
    <key>CFBundleIdentifier</key>
    <string>{bundle_id}</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>CFBundleExecutable</key>
    <string>{binary_name}</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>LSMinimumSystemVersion</key>
    <string>12.0</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.social-networking</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
    <key>NSPrincipalClass</key>
    <string>NSApplication</string>
    <key>NSRequiresAquaSystemAppearance</key>
    <false/>
    <key>NSAppTransportSecurity</key>
    <dict>
        <key>NSAllowsArbitraryLoads</key>
        <true/>
    </dict>
    <key>NSMicrophoneUsageDescription</key>
    <string>Fabushi needs microphone access for voice messages and calls.</string>
    <key>NSSpeechRecognitionUsageDescription</key>
    <string>Fabushi uses macOS Speech Recognition to transcribe voice messages so AI bots can understand and reply to them.</string>
    <key>NSCameraUsageDescription</key>
    <string>Fabushi needs camera access for video calls and media capture.</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>Fabushi needs Screen &amp; System Audio Recording access to stream your desktop during Remote Control.</string>
    <key>NSAppleEventsUsageDescription</key>
    <string>Fabushi needs automation access to assist with remote desktop control.</string>
    <key>NSHumanReadableCopyright</key>
    <string>Copyright © 2026 Fabushi Contributors. Apache-2.0.</string>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeRole</key>
            <string>Editor</string>
            <key>CFBundleURLName</key>
            <string>{bundle_id}</string>
            <key>CFBundleURLSchemes</key>
            <array>
{url_schemes_xml}
            </array>
        </dict>
    </array>
</dict>
</plist>
"""
    with open(info_plist, "w", encoding="utf-8") as f:
        f.write(plist_content)
    os.chmod(info_plist, 0o644)

    # 3. Write PkgInfo
    pkg_info = contents_dir / "PkgInfo"
    with open(pkg_info, "wb") as f:
        f.write(b"APPL????\n")
    os.chmod(pkg_info, 0o644)

    # 4. Install AppIcon.icns
    icns_path = resources_dir / "AppIcon.icns"
    generate_icns(repo_root, icns_path, is_beta=is_beta)

    # 4b. Bundle desktop assets/themes/icons/wallpapers/avatars into Contents/Resources/assets
    src_assets = repo_root / "crates" / "fabushi_desktop" / "assets"
    if src_assets.is_dir():
        dest_assets = resources_dir / "assets"
        shutil.copytree(
            src_assets,
            dest_assets,
            dirs_exist_ok=True,
            ignore=shutil.ignore_patterns(".DS_Store", "._*", "AppIcon.icns", "AppIcon-512.png", "AppIcon-Beta.icns", "AppIcon-Beta-512.png", "AppIcon-Beta.ico"),
        )
        for avatar_subdir in ("openbot_plush", "shanhaijing_avatars"):
            src_sub = src_assets / avatar_subdir
            dest_sub = dest_assets / avatar_subdir
            if src_sub.is_dir():
                shutil.copytree(
                    src_sub,
                    dest_sub,
                    dirs_exist_ok=True,
                    ignore=shutil.ignore_patterns(".DS_Store", "._*"),
                )
                webp_count = sum(1 for p in dest_sub.rglob("*.webp") if p.is_file())
                log(f"Bundled {avatar_subdir} into {dest_sub} ({webp_count} .webp assets)")
        log(f"Bundled desktop assets into {dest_assets}")

    # 4c. Bundle launchd plists into Contents/Resources/
    for plist_name in (
        "com.ombhrum.fabushi.agent.plist",
        "com.ombhrum.fabushi.daemon.plist",
    ):
        plist_src = repo_root / "scripts" / "macos" / plist_name
        if plist_src.is_file():
            plist_dst = resources_dir / plist_name
            shutil.copy2(plist_src, plist_dst)
            os.chmod(plist_dst, 0o644)
            log(f"Bundled launchd plist into {plist_dst}")

    # 5. Sign app bundle (Developer ID hardened runtime if configured, else ad-hoc)
    codesign_bundle(app_dir, sign_identity=sign_identity, entitlements=entitlements)
    log(f"Successfully constructed macOS App Bundle: {app_dir}")
    return app_dir


def build_macos_installer_app(
    repo_root: Path,
    dist_dir: Path,
    app_name: str,
    bundle_id: str,
    version: str,
    sign_identity: str | None = None,
) -> Path | None:
    """Builds a native Swift/AppKit 1-click installer wizard app ('Install Fabushi.app') for the DMG."""
    if platform.system() != "Darwin":
        return None
    swift_src = repo_root / "scripts" / "macos" / "FabushiInstaller.swift"
    swiftc_bin = shutil.which("swiftc")
    if not swift_src.is_file() or not swiftc_bin:
        log("FabushiInstaller.swift or swiftc unavailable; skipping native installer wizard app.")
        return None

    installer_name = f"Install {app_name}"
    installer_app = dist_dir / f"{installer_name}.app"
    if installer_app.exists():
        shutil.rmtree(installer_app)

    contents_dir = installer_app / "Contents"
    macos_dir = contents_dir / "MacOS"
    resources_dir = contents_dir / "Resources"
    macos_dir.mkdir(parents=True, exist_ok=True)
    resources_dir.mkdir(parents=True, exist_ok=True)

    exec_name = "FabushiInstaller"
    dest_bin = macos_dir / exec_name
    log(f"Compiling native macOS installer wizard: {installer_app.name}...")
    subprocess.run(
        [
            swiftc_bin,
            "-O",
            "-framework",
            "Cocoa",
            str(swift_src),
            "-o",
            str(dest_bin),
        ],
        check=True,
    )
    os.chmod(dest_bin, 0o755)

    installer_bundle_id = f"{bundle_id}.installer"
    info_plist = contents_dir / "Info.plist"
    plist_content = f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>{installer_name}</string>
    <key>CFBundleDisplayName</key>
    <string>{installer_name}</string>
    <key>CFBundleIdentifier</key>
    <string>{installer_bundle_id}</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>CFBundleExecutable</key>
    <string>{exec_name}</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>LSMinimumSystemVersion</key>
    <string>12.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSPrincipalClass</key>
    <string>NSApplication</string>
</dict>
</plist>
"""
    info_plist.write_text(plist_content, encoding="utf-8")
    os.chmod(info_plist, 0o644)

    pkg_info = contents_dir / "PkgInfo"
    pkg_info.write_bytes(b"APPL????\n")
    os.chmod(pkg_info, 0o644)

    generate_icns(repo_root, resources_dir / "AppIcon.icns")
    codesign_bundle(installer_app, sign_identity=sign_identity, entitlements=None)
    log(f"Successfully constructed native installer wizard: {installer_app}")
    return installer_app


def mirror_compat_bundle(
    primary_app: Path,
    dist_dir: Path,
    compat_name: str = "Fabushi",
    sign_identity: str | None = None,
    entitlements: Path | None = None,
) -> Path:
    """Maintains dist/Fabushi.app mirror for existing CI & evidence verification scripts."""
    compat_app = dist_dir / f"{compat_name}.app"
    if compat_app == primary_app:
        return compat_app
    if compat_app.exists():
        shutil.rmtree(compat_app)
    if platform.system() == "Darwin" and shutil.which("ditto"):
        subprocess.run(["ditto", str(primary_app), str(compat_app)], check=True)
    else:
        shutil.copytree(primary_app, compat_app, symlinks=True)
    if not sign_identity:
        codesign_bundle(compat_app, sign_identity=None, entitlements=entitlements)
    log(f"Mirrored compatibility bundle: {compat_app}")
    return compat_app


def package_standalone_bin(dist_dir: Path, source_bin: Path, binary_name: str) -> Path:
    bin_dir = dist_dir / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    dest_bin = bin_dir / binary_name
    shutil.copy2(source_bin, dest_bin)
    os.chmod(dest_bin, 0o755)
    log(f"Installed standalone binary: {dest_bin} ({dest_bin.stat().st_size} bytes)")
    return dest_bin


def create_app_zip(dist_dir: Path, app_dir: Path, app_name: str, version: str, arch: str) -> Path:
    prefix = artifact_prefix_for_app(app_name)
    zip_name = f"{prefix}-{version}-macos-{arch}.zip"
    zip_path = dist_dir / zip_name
    if zip_path.exists():
        zip_path.unlink()

    if platform.system() == "Darwin" and shutil.which("ditto"):
        subprocess.run(
            ["ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", str(app_dir), str(zip_path)],
            check=True,
        )
    else:
        with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
            for root, _, files in os.walk(app_dir):
                for file in sorted(files):
                    if file == ".DS_Store" or file.startswith("._"):
                        continue
                    full_path = Path(root) / file
                    rel_path = full_path.relative_to(app_dir.parent)
                    info = zipfile.ZipInfo.from_file(full_path, arcname=str(rel_path))
                    if os.access(full_path, os.X_OK):
                        info.external_attr = (0o100755 & 0xFFFF) << 16
                    else:
                        info.external_attr = (0o100644 & 0xFFFF) << 16
                    with open(full_path, "rb") as fh:
                        zf.writestr(info, fh.read(), compress_type=zipfile.ZIP_DEFLATED)

    os.chmod(zip_path, 0o644)
    log(f"Created auto-update ZIP: {zip_path} ({zip_path.stat().st_size} bytes)")
    return zip_path


def resolve_dmgbuild_executable(explicit: str | None = None) -> str | None:
    """Resolves the `dmgbuild` CLI binary if installed."""
    candidates = [explicit, os.environ.get("DMGBUILD_BIN", "").strip() or None]
    for cand in candidates:
        if cand and Path(cand).is_file():
            return str(Path(cand).resolve())
    return shutil.which("dmgbuild")


def resolve_dmg_background_path(repo_root: Path) -> Path | None:
    """Locates the 1x macOS DMG background PNG (dmgbuild auto-pairs it with @2x via tiffutil)."""
    bg_1x = repo_root / "scripts" / "macos" / "dmg_background.png"
    if bg_1x.is_file():
        return bg_1x
    return None


def build_dmgbuild_settings(
    app_dir: Path,
    volume_icns: Path | None,
    background_png: Path | None,
) -> dict[str, object]:
    """Constructs the dmgbuild settings dictionary for the clean 2-icon drag-to-Applications popup."""
    # Note: Do NOT include app_dir.name in `hide_extensions`. Calling `SetFile -a E` on an
    # already-signed `.app` bundle adds a `com.apple.FinderInfo` xattr that causes
    # `codesign --verify --deep --strict` to fail ("Disallowed xattr com.apple.FinderInfo").
    # macOS Finder hides `.app` extensions automatically on application bundles.
    settings: dict[str, object] = {
        "format": "ULFO",
        "filesystem": "HFS+",
        "files": [str(app_dir)],
        "symlinks": {"Applications": "/Applications"},
        # Never run `SetFile -a E` on a signed .app bundle: it attaches com.apple.FinderInfo xattr,
        # which breaks `codesign --verify --strict`. macOS Finder hides `.app` extensions natively.
        "hide_extensions": [],
        "show_status_bar": False,
        "show_tab_view": False,
        "show_toolbar": False,
        "show_pathbar": False,
        "show_sidebar": False,
        "sidebar_width": 0,
        "window_rect": (DMG_WINDOW_ORIGIN, DMG_WINDOW_SIZE),
        "default_view": "icon-view",
        "show_icon_preview": False,
        "show_item_info": False,
        "arrange_by": None,
        "grid_offset": (0, 0),
        "grid_spacing": DMG_GRID_SPACING,
        "scroll_position": (0, 0),
        "label_pos": "bottom",
        "text_size": DMG_TEXT_SIZE,
        "icon_size": DMG_ICON_SIZE,
        "icon_locations": {
            app_dir.name: DMG_APP_ICON_POS,
            "Applications": DMG_APPLICATIONS_ICON_POS,
        },
    }
    if volume_icns and volume_icns.is_file():
        settings["icon"] = str(volume_icns)
    if background_png and background_png.is_file():
        settings["background"] = str(background_png)
    return settings


def write_dmgbuild_settings_file(settings_path: Path, settings: dict[str, object]) -> None:
    """Serializes a dmgbuild Python settings file cleanly."""
    lines = ["# Auto-generated by scripts/package_release.py"]
    for key, value in settings.items():
        lines.append(f"{key} = {value!r}")
    settings_path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def create_macos_dmg(
    dist_dir: Path,
    app_dir: Path,
    app_name: str,
    version: str,
    arch: str,
    installer_app: Path | None = None,
    sign_identity: str | None = None,
    notarize: bool = False,
    repo_root: Path | None = None,
    dmgbuild_bin: str | None = None,
    require_styled_dmg: bool = False,
) -> Path | None:
    if platform.system() != "Darwin":
        log("Not running on Darwin, skipping .dmg creation.")
        return None

    resolved_repo_root = repo_root or Path(__file__).resolve().parent.parent
    dmg_path = dist_dir / f"{artifact_prefix_for_app(app_name)}-{version}-macos-{arch}.dmg"
    if dmg_path.exists():
        dmg_path.unlink()

    volume_name = f"{app_name} {version}"
    volume_icns = app_dir / "Contents" / "Resources" / "AppIcon.icns"
    if not volume_icns.is_file():
        fallback_icns = resolved_repo_root / "crates" / "fabushi_desktop" / "assets" / "AppIcon.icns"
        volume_icns = fallback_icns if fallback_icns.is_file() else None
    background_png = resolve_dmg_background_path(resolved_repo_root)
    dmgbuild_exe = resolve_dmgbuild_executable(dmgbuild_bin)

    if require_styled_dmg:
        if not dmgbuild_exe:
            raise RuntimeError(
                "--require-styled-dmg was requested, but `dmgbuild` was not found on PATH or $DMGBUILD_BIN. "
                "Install it with: pip install 'dmgbuild>=1.6.7'"
            )
        if not background_png or not background_png.is_file():
            raise RuntimeError(
                f"--require-styled-dmg was requested, but DMG background artwork is missing at "
                f"{resolved_repo_root / 'scripts' / 'macos' / 'dmg_background.png'}"
            )

    if dmgbuild_exe:
        work_dir = Path(tempfile.mkdtemp(prefix="fabushi-dmgbuild-"))
        try:
            settings = build_dmgbuild_settings(
                app_dir=app_dir,
                volume_icns=volume_icns,
                background_png=background_png,
            )
            settings_path = work_dir / "dmg_settings.py"
            write_dmgbuild_settings_file(settings_path, settings)
            log(
                f"Building styled drag-to-Applications DMG via dmgbuild "
                f"(volume={volume_name!r}, background={background_png.name if background_png else None})..."
            )
            env = {**os.environ, "PYTHONIOENCODING": "utf-8"}
            res = subprocess.run(
                [dmgbuild_exe, "-s", str(settings_path), volume_name, str(dmg_path)],
                capture_output=True,
                text=True,
                env=env,
            )
            if res.returncode != 0:
                log(f"ERROR: dmgbuild failed (exit {res.returncode}):\n{res.stdout}\n{res.stderr}")
                raise subprocess.CalledProcessError(
                    res.returncode,
                    [dmgbuild_exe, "-s", str(settings_path), volume_name, str(dmg_path)],
                    output=res.stdout,
                    stderr=res.stderr,
                )
            if res.stdout.strip():
                log(res.stdout.strip())
        finally:
            shutil.rmtree(work_dir, ignore_errors=True)
    else:
        if not shutil.which("hdiutil"):
            log("Neither dmgbuild nor hdiutil is available on this host, skipping .dmg creation.")
            return None
        log(
            "WARNING: dmgbuild not found; falling back to plain hdiutil DMG "
            "(install `dmgbuild>=1.6.7` for styled drag-to-Applications window)."
        )
        stage_dir = Path(tempfile.mkdtemp(prefix="fabushi-dmg-"))
        try:
            staged_app = stage_dir / app_dir.name
            if shutil.which("ditto"):
                subprocess.run(["ditto", str(app_dir), str(staged_app)], check=True)
            else:
                shutil.copytree(app_dir, staged_app, symlinks=True)

            if installer_app and installer_app.exists():
                staged_installer = stage_dir / installer_app.name
                if shutil.which("ditto"):
                    subprocess.run(["ditto", str(installer_app), str(staged_installer)], check=True)
                else:
                    shutil.copytree(installer_app, staged_installer, symlinks=True)

            os.symlink("/Applications", stage_dir / "Applications")

            subprocess.run(
                [
                    "hdiutil",
                    "create",
                    "-volname",
                    volume_name,
                    "-srcfolder",
                    str(stage_dir),
                    "-ov",
                    "-format",
                    "ULFO",
                    str(dmg_path),
                ],
                check=True,
                capture_output=True,
            )
        finally:
            shutil.rmtree(stage_dir, ignore_errors=True)

    os.chmod(dmg_path, 0o644)

    if sign_identity and shutil.which("codesign"):
        cmd = ["codesign", "--force"]
        if "Developer ID Application" in sign_identity:
            cmd.append("--timestamp")
        cmd.extend(["--sign", sign_identity, str(dmg_path)])
        run_signing_cmd_with_retry(cmd)
        if "Developer ID Application" in sign_identity:
            log(f"Developer ID signed macOS DMG: {dmg_path.name}")
        else:
            log(f"Signed macOS DMG ({sign_identity}): {dmg_path.name}")

    if notarize:
        notarize_and_staple_target(dmg_path, is_app_bundle=False)

    log(f"Created macOS DMG installer: {dmg_path} ({dmg_path.stat().st_size} bytes)")
    return dmg_path


def create_macos_pkg(
    repo_root: Path,
    dist_dir: Path,
    app_dir: Path,
    app_name: str,
    bundle_id: str,
    version: str,
    arch: str,
    installer_sign_identity: str | None = None,
    notarize: bool = False,
    binary_name: str = "gpui_telegram_desktop",
) -> Path | None:
    if platform.system() != "Darwin" or not shutil.which("pkgbuild"):
        log("pkgbuild unavailable on this host, skipping .pkg creation.")
        return None
    if notarize and not installer_sign_identity:
        log(
            "Skipping unsigned .pkg in notarized release mode (no Developer ID Installer certificate in keychain). "
            "Users should install via the signed & notarized drag-to-Applications .dmg."
        )
        return None

    pkg_path = dist_dir / f"{artifact_prefix_for_app(app_name)}-{version}-macos-{arch}.pkg"
    cli_link_name = "fabushi-beta" if is_prerelease_version(version) else "fabushi"
    if pkg_path.exists():
        pkg_path.unlink()

    work_dir = Path(tempfile.mkdtemp(prefix="fabushi-pkg-"))
    try:
        pkg_root = work_dir / "root"
        apps_dir = pkg_root / "Applications"
        apps_dir.mkdir(parents=True, exist_ok=True)
        staged_app = apps_dir / app_dir.name
        if shutil.which("ditto"):
            subprocess.run(["ditto", str(app_dir), str(staged_app)], check=True)
        else:
            shutil.copytree(app_dir, staged_app, symlinks=True)

        # Stage launchd LaunchAgents and LaunchDaemons plists
        launch_agents_dir = pkg_root / "Library" / "LaunchAgents"
        launch_daemons_dir = pkg_root / "Library" / "LaunchDaemons"
        launch_agents_dir.mkdir(parents=True, exist_ok=True)
        launch_daemons_dir.mkdir(parents=True, exist_ok=True)

        agent_plist_src = repo_root / "scripts" / "macos" / "com.ombhrum.fabushi.agent.plist"
        if not agent_plist_src.is_file():
            agent_plist_src = app_dir / "Contents" / "Resources" / "com.ombhrum.fabushi.agent.plist"
        if agent_plist_src.is_file():
            agent_plist_dst = launch_agents_dir / "com.ombhrum.fabushi.agent.plist"
            shutil.copy2(agent_plist_src, agent_plist_dst)
            os.chmod(agent_plist_dst, 0o644)

        daemon_plist_src = repo_root / "scripts" / "macos" / "com.ombhrum.fabushi.daemon.plist"
        if not daemon_plist_src.is_file():
            daemon_plist_src = app_dir / "Contents" / "Resources" / "com.ombhrum.fabushi.daemon.plist"
        if daemon_plist_src.is_file():
            daemon_plist_dst = launch_daemons_dir / "com.ombhrum.fabushi.daemon.plist"
            shutil.copy2(daemon_plist_src, daemon_plist_dst)
            os.chmod(daemon_plist_dst, 0o644)

        # Post-install script: register CLI symlink, launchd daemon/agent, LaunchServices & open Fabushi
        scripts_dir = work_dir / "scripts"
        scripts_dir.mkdir(parents=True, exist_ok=True)
        postinstall = scripts_dir / "postinstall"
        postinstall.write_text(
            f"""#!/bin/bash
set -euo pipefail
APP_PATH="/Applications/{app_name}.app"
LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister"
if [ -x "$LSREGISTER" ]; then
  "$LSREGISTER" -f "$APP_PATH" || true
fi

if [ -x "$APP_PATH/Contents/Helpers/fabushi" ]; then
  mkdir -p /usr/local/bin && ln -sf "/Applications/{app_name}.app/Contents/Helpers/fabushi" /usr/local/bin/{cli_link_name}
elif [ -x "$APP_PATH/Contents/MacOS/{binary_name}" ]; then
  mkdir -p /usr/local/bin && ln -sf "/Applications/{app_name}.app/Contents/MacOS/{binary_name}" /usr/local/bin/{cli_link_name}
fi

DAEMON_PLIST="/Library/LaunchDaemons/com.ombhrum.fabushi.daemon.plist"
if [ -f "$DAEMON_PLIST" ]; then
  chown root:wheel "$DAEMON_PLIST" || true
  chmod 644 "$DAEMON_PLIST" || true
  launchctl bootout system/com.ombhrum.fabushi.daemon >/dev/null 2>&1 || true
  launchctl bootstrap system "$DAEMON_PLIST" || true
  launchctl kickstart -k system/com.ombhrum.fabushi.daemon >/dev/null 2>&1 || true
fi

CONSOLE_USER="$(stat -f%Su /dev/console 2>/dev/null || true)"
AGENT_PLIST="/Library/LaunchAgents/com.ombhrum.fabushi.agent.plist"
if [ -f "$AGENT_PLIST" ]; then
  chown root:wheel "$AGENT_PLIST" || true
  chmod 644 "$AGENT_PLIST" || true
fi
if [ -n "$CONSOLE_USER" ] && [ "$CONSOLE_USER" != "root" ] && [ "$CONSOLE_USER" != "loginwindow" ]; then
  CONSOLE_UID="$(id -u "$CONSOLE_USER" 2>/dev/null || true)"
  if [ -n "$CONSOLE_UID" ] && [ -f "$AGENT_PLIST" ]; then
    launchctl bootout "gui/$CONSOLE_UID/com.ombhrum.fabushi.agent" >/dev/null 2>&1 || true
    launchctl bootstrap "gui/$CONSOLE_UID" "$AGENT_PLIST" || true
    launchctl kickstart -k "gui/$CONSOLE_UID/com.ombhrum.fabushi.agent" >/dev/null 2>&1 || true
  fi
  sudo -u "$CONSOLE_USER" /usr/bin/open -a "$APP_PATH" || true
fi
exit 0
""",
            encoding="utf-8",
        )
        os.chmod(postinstall, 0o755)

        comp_plist = work_dir / "components.plist"
        subprocess.run(
            ["pkgbuild", "--analyze", "--root", str(pkg_root), str(comp_plist)],
            check=True,
            capture_output=True,
        )
        with open(comp_plist, "rb") as f:
            components = plistlib.load(f)
        for comp in components:
            comp["BundleIsRelocatable"] = False
            comp["BundleHasStrictIdentifier"] = True
            comp["BundleIsVersionChecked"] = False
            comp["BundleOverwriteAction"] = "upgrade"
        with open(comp_plist, "wb") as f:
            plistlib.dump(components, f)

        comp_pkg = work_dir / "component.pkg"
        pkg_env = {**os.environ, "COPYFILE_DISABLE": "1"}
        subprocess.run(
            [
                "pkgbuild",
                "--root",
                str(pkg_root),
                "--component-plist",
                str(comp_plist),
                "--scripts",
                str(scripts_dir),
                "--identifier",
                bundle_id,
                "--version",
                version,
                "--install-location",
                "/",
                str(comp_pkg),
            ],
            check=True,
            capture_output=True,
            env=pkg_env,
        )

        if shutil.which("productbuild"):
            prod_cmd = ["productbuild", "--package", str(comp_pkg)]
            if installer_sign_identity:
                prod_cmd.extend(["--sign", installer_sign_identity, "--timestamp"])
            prod_cmd.append(str(pkg_path))
            run_signing_cmd_with_retry(
                prod_cmd,
                env=pkg_env,
                capture_output=True,
            )
        else:
            shutil.copy2(comp_pkg, pkg_path)

        os.chmod(pkg_path, 0o644)

        if notarize and installer_sign_identity:
            notarize_and_staple_target(pkg_path, is_app_bundle=False)

        log(f"Created macOS PKG click-to-install package: {pkg_path} ({pkg_path.stat().st_size} bytes)")
        return pkg_path
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)


def compute_sha256(filepath: Path) -> str:
    h = hashlib.sha256()
    with open(filepath, "rb") as f:
        while chunk := f.read(65536):
            h.update(chunk)
    return h.hexdigest()


def generate_latest_mac_manifest(
    dist_dir: Path,
    version: str,
    arch: str,
    zip_path: Path,
    dmg_path: Path | None,
    pkg_path: Path | None,
) -> Path:
    manifest_path = dist_dir / "latest-mac.json"
    tag_name = f"v{version}"
    base_url = f"https://github.com/{GITHUB_REPO}/releases/download/{tag_name}"
    plat_key = "darwin-x86_64" if arch in ("x86_64", "amd64") else "darwin-arm64"

    entry = {
        "zip_url": f"{base_url}/{zip_path.name}",
        "zip_sha256": compute_sha256(zip_path),
        "zip_size": zip_path.stat().st_size,
    }
    if dmg_path and dmg_path.exists():
        entry["dmg_url"] = f"{base_url}/{dmg_path.name}"
    if pkg_path and pkg_path.exists():
        entry["pkg_url"] = f"{base_url}/{pkg_path.name}"

    manifest = {
        "version": version,
        "tag_name": tag_name,
        "published_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "release_notes": f"Fabushi Desktop {tag_name} (macOS {arch})",
        "platforms": {
            plat_key: entry,
            "darwin-universal": entry,
        },
    }
    with open(manifest_path, "w", encoding="utf-8") as f:
        json.dump(manifest, f, indent=2)
        f.write("\n")
    os.chmod(manifest_path, 0o644)
    log(f"Generated auto-updater manifest: {manifest_path}")
    return manifest_path


def generate_release_notes(
    dist_dir: Path,
    app_name: str,
    version: str,
    git_commit: str,
    arch: str,
) -> Path:
    notes_path = dist_dir / "RELEASE_NOTES.md"
    now_utc = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")

    content = f"""# {app_name} Desktop Client — Release v{version}

- **Release Timestamp**: `{now_utc}`
- **Git Commit**: `{git_commit}`
- **Target Platform**: macOS Darwin ({arch})
- **Build Mode**: Production Release (`opt-level=3`, `panic=abort`, `debug=0`, `strip=symbols`, `lto=thin`, `incremental=false`)

## Production Cloud Endpoints
The {app_name} desktop client connects directly to the production cloud infrastructure on Google Cloud Platform:
- **Rust Telegram Server Gateway (HTTP/WS)**: `http://34.46.77.133:8080`
- **Node.js AI Gateway (DeepSeek SSE Stream)**: `http://34.46.77.133:8788`

## Installers & Auto-Update Artifacts
- `{app_name}-{version}-macos-{arch}.pkg`: Double-click native macOS installer placing `{app_name}.app` into `/Applications`.
- `{app_name}-{version}-macos-{arch}.dmg`: Drag-and-drop macOS disk image containing `{app_name}.app` and `/Applications` shortcut.
- `{app_name}-{version}-macos-{arch}.zip`: Self-contained app bundle archive used by the in-app one-click updater.
- `latest-mac.json`: Auto-updater release manifest pointing to `https://github.com/{GITHUB_REPO}/releases`.
- `{app_name}.app/`: Standalone macOS Application Bundle (`com.ombhrum.fabushi`) with multi-call `Contents/MacOS/gpui_telegram_desktop` (serving both GUI and `fabushi` CLI) & `Contents/Helpers/fabushi-remote-daemon`.
- `bin/gpui_telegram_desktop`, `bin/fabushi-remote-daemon`: Standalone executable binaries.
- `SHA256SUMS`: Cryptographic digests for all deliverables.
"""
    with open(notes_path, "w", encoding="utf-8") as f:
        f.write(content)
    os.chmod(notes_path, 0o644)
    log(f"Generated release notes: {notes_path}")
    return notes_path


def _tar_clean_filter(tarinfo: tarfile.TarInfo) -> tarfile.TarInfo | None:
    base = os.path.basename(tarinfo.name)
    if base == ".DS_Store" or base.startswith("._"):
        return None
    return tarinfo


def create_release_tarballs(
    dist_dir: Path,
    app_dir: Path,
    bin_dir: Path,
    notes_file: Path,
    version: str,
    arch: str,
) -> list[Path]:
    tarball_name = f"gpui_telegram_desktop-v{version}-macos-{arch}.tar.gz"
    tarball_path = dist_dir / tarball_name

    log(f"Creating release archive: {tarball_path}...")
    tar_bin = shutil.which("tar")
    compressor = shutil.which("pigz") or shutil.which("gzip")
    same_parent = all(
        p.parent.resolve() == dist_dir.resolve()
        for p in (app_dir, bin_dir, notes_file)
    )
    used_fast_tar = False
    if tar_bin and compressor and same_parent:
        env = {**os.environ, "COPYFILE_DISABLE": "1"}
        tar_cmd = [
            tar_bin,
            "--exclude=.DS_Store",
            "--exclude=._*",
            "-C",
            str(dist_dir),
            "-cf",
            "-",
            app_dir.name,
            bin_dir.name,
            notes_file.name,
        ]
        comp_cmd = [compressor, "-6"]
        try:
            with open(tarball_path, "wb") as out_f:
                p_tar = subprocess.Popen(tar_cmd, stdout=subprocess.PIPE, env=env)
                p_comp = subprocess.Popen(comp_cmd, stdin=p_tar.stdout, stdout=out_f)
                assert p_tar.stdout is not None
                p_tar.stdout.close()
                comp_rc = p_comp.wait()
                tar_rc = p_tar.wait()
            if tar_rc == 0 and comp_rc == 0:
                used_fast_tar = True
            else:
                log(
                    f"WARNING: fast tar/gzip pipeline exited ({tar_rc}, {comp_rc}); "
                    "falling back to Python tarfile"
                )
        except OSError as exc:
            log(f"WARNING: fast tar/gzip pipeline unavailable ({exc}); falling back to Python tarfile")

    if not used_fast_tar:
        with tarfile.open(tarball_path, "w:gz", compresslevel=6) as tar:
            tar.add(str(app_dir), arcname=app_dir.name, filter=_tar_clean_filter)
            tar.add(str(bin_dir), arcname=bin_dir.name, filter=_tar_clean_filter)
            tar.add(str(notes_file), arcname=notes_file.name, filter=_tar_clean_filter)

    os.chmod(tarball_path, 0o644)
    log(f"Created archive: {tarball_path} ({tarball_path.stat().st_size} bytes)")

    alias_name = f"gpui_telegram_desktop-v{version}-macos-universal_or_arm64.tar.gz"
    alias_path = dist_dir / alias_name
    shutil.copyfile(tarball_path, alias_path)
    os.chmod(alias_path, 0o644)
    log(f"Created release alias: {alias_path}")

    return [tarball_path, alias_path]


def generate_sha256sums(dist_dir: Path) -> Path:
    sums_file = dist_dir / "SHA256SUMS"
    lines = []

    entries = []
    bin_dir = dist_dir / "bin"
    if bin_dir.is_dir():
        for bin_item in sorted(bin_dir.iterdir()):
            if bin_item.is_file() and not bin_item.name.startswith("."):
                entries.append(bin_item)

    for item in sorted(dist_dir.iterdir()):
        if item.is_file() and item.name != "SHA256SUMS" and not item.name.startswith("."):
            entries.append(item)

    for p in entries:
        rel_path = p.relative_to(dist_dir)
        digest = compute_sha256(p)
        lines.append(f"{digest}  {rel_path}\n")

    with open(sums_file, "w", encoding="utf-8") as f:
        f.writelines(lines)
    os.chmod(sums_file, 0o644)

    log(f"Generated SHA256 checksums at {sums_file}:")
    for line in lines:
        log(f"  {line.strip()}")
    return sums_file


def stop_stale_app_instances(app_name: str):
    """Terminates stale Fabushi/Fabushi desktop app instances without touching FabushiSupervisor."""
    patterns = [
        f"/Applications/{app_name}.app/Contents/MacOS/",
        "dist/Fabushi.app/Contents/MacOS/gpui_telegram_desktop",
        f"dist/{app_name}.app/Contents/MacOS/gpui_telegram_desktop",
    ]
    for pat in patterns:
        subprocess.run(["pkill", "-f", pat], check=False, capture_output=True)


def install_to_applications(
    app_dir: Path,
    app_name: str,
    sign_identity: str | None = None,
    entitlements: Path | None = None,
    binary_name: str = "gpui_telegram_desktop",
):
    if platform.system() != "Darwin":
        log("--install-to-applications is macOS-only; skipping.")
        return

    stop_stale_app_instances(app_name)
    target_app = Path("/Applications") / f"{app_name}.app"
    if target_app.exists():
        log(f"Removing previous bundle at {target_app}...")
        shutil.rmtree(target_app)

    log(f"Installing {app_dir} -> {target_app}...")
    if shutil.which("ditto"):
        subprocess.run(["ditto", str(app_dir), str(target_app)], check=True)
    else:
        shutil.copytree(app_dir, target_app, symlinks=True)

    # Preserve existing verified signature copied via ditto so we never clobber a
    # Developer ID / local dev certificate signature with an ad-hoc CDHash!
    sig_ok = (
        shutil.which("codesign") is not None
        and subprocess.run(
            ["codesign", "--verify", "--deep", "--strict", str(target_app)],
            check=False,
            capture_output=True,
        ).returncode
        == 0
    )
    if not sig_ok:
        codesign_bundle(target_app, sign_identity=sign_identity, entitlements=entitlements)

    lsregister = "/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister"
    if Path(lsregister).exists():
        # Unregister build-tree staging bundles in dist/ so LaunchServices & TCC
        # never resolve com.ombhrum.fabushi to a stale ad-hoc dist/ copy over /Applications.
        staging_dir = app_dir.parent
        for stale_bundle in (staging_dir / f"{app_name}.app", staging_dir / "Fabushi.app"):
            if stale_bundle.exists() and stale_bundle.resolve() != target_app.resolve():
                subprocess.run([lsregister, "-u", str(stale_bundle)], check=False, capture_output=True)
        subprocess.run([lsregister, "-f", str(target_app)], check=False, capture_output=True)
        log("Registered bundle in macOS LaunchServices (unregistered dist/ staging copies).")
    if shutil.which("mdimport"):
        subprocess.run(["mdimport", str(target_app)], check=False, capture_output=True)
        log("Triggered Spotlight metadata indexing via mdimport.")

    bundled_cli = target_app / "Contents" / "Helpers" / "fabushi"
    if not bundled_cli.is_file():
        bundled_cli = target_app / "Contents" / "MacOS" / binary_name
    if bundled_cli.is_file():
        linked = False
        cli_name = "fabushi-beta" if "beta" in app_name.lower() else "fabushi"
        sys_cli = Path("/usr/local/bin") / cli_name
        try:
            sys_cli.parent.mkdir(parents=True, exist_ok=True)
            if sys_cli.is_symlink() or sys_cli.exists():
                sys_cli.unlink()
            os.symlink(bundled_cli, sys_cli)
            log(f"Linked unified CLI: {sys_cli} -> {bundled_cli}")
            linked = True
        except OSError as e:
            log(f"Could not symlink {sys_cli} ({e}); falling back to ~/.local/bin/fabushi")
        if not linked:
            user_cli = Path.home() / ".local" / "bin" / cli_name
            user_cli.parent.mkdir(parents=True, exist_ok=True)
            if user_cli.is_symlink() or user_cli.exists():
                user_cli.unlink()
            os.symlink(bundled_cli, user_cli)
            log(f"Linked unified CLI: {user_cli} -> {bundled_cli}")


def main():
    args = parse_args()
    repo_root = resolve_repo_root(args.repo_root)
    target_dir = Path(args.target_dir).resolve() if args.target_dir else repo_root / "target"
    dist_dir = Path(args.dist_dir).resolve() if args.dist_dir else repo_root / "dist"

    cargo_version = extract_version_from_cargo(repo_root)
    version = args.version.strip().lstrip("v") if args.version else cargo_version
    if version != cargo_version:
        raise RuntimeError(
            f"Release version mismatch: --version requested {version!r}, but Cargo.toml "
            f"[workspace.package].version is {cargo_version!r}. Bump Cargo.toml before tagging "
            "or packaging so compiled binaries do not report a stale version and trigger an update loop."
        )
    git_commit = get_git_commit(repo_root)
    arch = platform.machine() or "arm64"
    app_name, bundle_id, is_beta = resolve_channel_identity(version, args.app_name, args.bundle_id)
    args.app_name = app_name
    args.bundle_id = bundle_id

    log(f"Target repository: {repo_root}")
    log(f"Release channel:   {'beta (side-by-side)' if is_beta else 'stable'}")
    log(f"App bundle name:   {args.app_name}.app ({args.bundle_id})")
    log(f"Release version:   v{version} (Commit: {git_commit})")
    log(f"Target platform:   {platform.system()} {arch}")
    log(f"Output directory:  {dist_dir}")

    # Step 1: Pre-packaging hygiene
    if not args.skip_clean:
        run_clean_hygiene(repo_root)

    # Step 2: Verify release binary exists
    release_bin = target_dir / "release" / args.binary_name
    if not release_bin.exists():
        if args.build_if_missing:
            log(f"Binary {release_bin} not found. Invoking 'cargo build --release --bin {args.binary_name}'...")
            subprocess.run(
                ["cargo", "build", "--release", "--bin", args.binary_name],
                cwd=str(repo_root),
                check=True,
            )
        else:
            log(f"ERROR: Release binary does not exist at {release_bin}.")
            log("Please run: cargo build --release --bin gpui_telegram_desktop")
            sys.exit(1)

    log(f"Verified release binary: {release_bin} ({release_bin.stat().st_size} bytes)")
    verify_compiled_binary_version(release_bin, version)

    # Step 2b: Resolve remote daemon (`fabushi-remote-daemon`) helper.
    # The unified `fabushi` CLI is served directly via multi-call `Contents/MacOS/gpui_telegram_desktop`
    # (dispatched when invoked via `/usr/local/bin/fabushi` symlink), eliminating ~35 MB of duplicate bundling.
    helper_bins: list[Path] = []
    for helper_name in ("fabushi-remote-daemon",):
        helper_path = target_dir / "release" / helper_name
        if not helper_path.exists() and args.build_if_missing:
            log(f"Helper {helper_path} not found. Invoking 'cargo build --release --bin {helper_name}'...")
            subprocess.run(
                ["cargo", "build", "--release", "--bin", helper_name],
                cwd=str(repo_root),
                check=True,
            )
        if helper_path.is_file():
            verify_compiled_binary_version(helper_path, version)
            helper_bins.append(helper_path)
            log(f"Verified helper binary: {helper_path} ({helper_path.stat().st_size} bytes)")
        else:
            log(f"WARNING: Helper binary not found at {helper_path}; skipping bundle copy.")

    # Step 3: Prepare dist directory
    dist_dir.mkdir(parents=True, exist_ok=True)

    # Step 4: Package standalone binaries
    package_standalone_bin(dist_dir, release_bin, args.binary_name)
    for helper_bin in helper_bins:
        package_standalone_bin(dist_dir, helper_bin, helper_bin.name)

    # Step 5: Package primary Fabushi.app bundle (drag-to-Applications DMG ships Fabushi.app + Applications cleanly)
    entitlements_path = (
        Path(args.entitlements).resolve()
        if args.entitlements
        else (repo_root / "scripts" / "macos" / "entitlements.plist")
    )
    if not entitlements_path.is_file():
        entitlements_path = None

    effective_sign_identity = args.sign_identity or detect_preferred_local_sign_identity()
    if effective_sign_identity and not args.sign_identity:
        log(f"Auto-selected stable local signing identity: {effective_sign_identity}")

    app_dir = build_macos_app_bundle(
        repo_root=repo_root,
        dist_dir=dist_dir,
        source_bin=release_bin,
        binary_name=args.binary_name,
        app_name=args.app_name,
        bundle_id=args.bundle_id,
        version=version,
        sign_identity=effective_sign_identity,
        entitlements=entitlements_path,
        helper_bins=helper_bins,
    )

    if args.notarize and platform.system() == "Darwin":
        if not args.sign_identity:
            raise RuntimeError("--notarize requires --sign-identity / MACOS_CODESIGN_IDENTITY")
        notarize_and_staple_target(app_dir, is_app_bundle=True)
        subprocess.run(
            ["spctl", "--assess", "--type", "execute", "--verbose=4", str(app_dir)],
            check=True,
        )

    compat_dir = mirror_compat_bundle(
        app_dir,
        dist_dir,
        "Fabushi",
        sign_identity=effective_sign_identity,
        entitlements=entitlements_path,
    )

    # Step 6: Generate Release Notes
    notes_file = generate_release_notes(dist_dir, args.app_name, version, git_commit, arch)

    # Step 7: Create ZIP, DMG, PKG & latest-mac.json
    zip_path = create_app_zip(dist_dir, app_dir, args.app_name, version, arch)
    dmg_path = create_macos_dmg(
        dist_dir,
        app_dir,
        args.app_name,
        version,
        arch,
        installer_app=None,
        sign_identity=args.sign_identity,
        notarize=args.notarize,
        repo_root=repo_root,
        dmgbuild_bin=args.dmgbuild,
        require_styled_dmg=args.require_styled_dmg,
    )
    pkg_path = create_macos_pkg(
        repo_root,
        dist_dir,
        app_dir,
        args.app_name,
        args.bundle_id,
        version,
        arch,
        installer_sign_identity=args.installer_sign_identity,
        notarize=args.notarize,
        binary_name=args.binary_name,
    )
    generate_latest_mac_manifest(dist_dir, version, arch, zip_path, dmg_path, pkg_path)

    # Step 8: Create legacy Release Tarball Archives (preserving CI compatibility)
    create_release_tarballs(
        dist_dir=dist_dir,
        app_dir=compat_dir,
        bin_dir=dist_dir / "bin",
        notes_file=notes_file,
        version=version,
        arch=arch,
    )

    # Step 9: Compute SHA256 Checksums
    generate_sha256sums(dist_dir)

    # Step 10: Optionally install to /Applications & register with Spotlight
    if args.install_to_applications:
        install_to_applications(
            app_dir,
            args.app_name,
            sign_identity=effective_sign_identity,
            entitlements=entitlements_path,
            binary_name=args.binary_name,
        )

    # Step 11: Post-packaging hygiene cleanup
    if not args.skip_clean:
        run_clean_hygiene(repo_root)

    log("=" * 60)
    log("Release packaging completed successfully!")
    log(f"Deliverables located in: {dist_dir}")
    log("=" * 60)


if __name__ == "__main__":
    main()
