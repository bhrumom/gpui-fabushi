import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "scripts"))
import package_release  # noqa: E402


class TestCreateMacosDmgSigning(unittest.TestCase):
    def _make_fake_app(self, root: Path) -> Path:
        app_dir = root / "Fabushi.app"
        macos_dir = app_dir / "Contents" / "MacOS"
        resources_dir = app_dir / "Contents" / "Resources"
        macos_dir.mkdir(parents=True)
        resources_dir.mkdir(parents=True)
        (macos_dir / "gpui_telegram_desktop").write_text("#!/bin/sh\nexit 0\n")
        (resources_dir / "AppIcon.icns").write_bytes(b"icns\x00\x00\x00\x08")
        return app_dir

    def _run_dmg_with_fake_codesign(
        self,
        sign_identity: str,
        *,
        with_dmgbuild: bool = True,
    ) -> tuple[list[str], dict[str, object] | None, list[str]]:
        with tempfile.TemporaryDirectory(prefix="gpui_dmg_sign_test_") as tmp:
            tmp_path = Path(tmp)
            app_dir = self._make_fake_app(tmp_path)
            dist_dir = tmp_path / "dist"
            dist_dir.mkdir()
            log_file = tmp_path / "codesign_calls.log"
            dmgbuild_args_log = tmp_path / "dmgbuild_args.log"
            captured_settings_copy = tmp_path / "captured_settings.py"
            bin_dir = tmp_path / "bin"
            bin_dir.mkdir()

            codesign_stub = bin_dir / "codesign"
            codesign_stub.write_text(
                f"#!/bin/sh\necho \"$@\" >> {str(log_file)!r}\nexit 0\n"
            )
            codesign_stub.chmod(codesign_stub.stat().st_mode | stat.S_IEXEC)

            hdiutil_stub = bin_dir / "hdiutil"
            hdiutil_stub.write_text(
                "#!/bin/sh\n"
                "eval last=\\${$#}\n"
                "echo dummy > \"$last\"\n"
                "exit 0\n"
            )
            hdiutil_stub.chmod(hdiutil_stub.stat().st_mode | stat.S_IEXEC)

            dmgbuild_bin: str | None = None
            if with_dmgbuild:
                dmgbuild_stub = bin_dir / "dmgbuild"
                dmgbuild_stub.write_text(
                    "#!/bin/sh\n"
                    f"printf '%s\\n' \"$@\" > {str(dmgbuild_args_log)!r}\n"
                    f"cp \"$2\" {str(captured_settings_copy)!r}\n"
                    "echo styled-dmg > \"$4\"\n"
                    "exit 0\n"
                )
                dmgbuild_stub.chmod(dmgbuild_stub.stat().st_mode | stat.S_IEXEC)
                dmgbuild_bin = str(dmgbuild_stub)

            old_path = os.environ.get("PATH", "")
            os.environ["PATH"] = f"{bin_dir}:{old_path}"
            try:
                with (
                    mock.patch.object(package_release.platform, "system", return_value="Darwin"),
                    mock.patch.object(
                        package_release,
                        "resolve_dmgbuild_executable",
                        return_value=dmgbuild_bin,
                    ),
                ):
                    dmg_path = package_release.create_macos_dmg(
                        dist_dir=dist_dir,
                        app_dir=app_dir,
                        app_name="Fabushi",
                        version="2.1.5",
                        arch="arm64",
                        sign_identity=sign_identity,
                        notarize=False,
                        repo_root=REPO_ROOT,
                        dmgbuild_bin=dmgbuild_bin,
                        require_styled_dmg=with_dmgbuild,
                    )
                self.assertIsNotNone(dmg_path)
                self.assertTrue(dmg_path.exists())
            finally:
                os.environ["PATH"] = old_path

            codesign_calls = log_file.read_text().strip().splitlines()
            settings_ns: dict[str, object] | None = None
            dmgbuild_args: list[str] = []
            if with_dmgbuild:
                settings_ns = {}
                exec(captured_settings_copy.read_text(encoding="utf-8"), {}, settings_ns)
                dmgbuild_args = dmgbuild_args_log.read_text(encoding="utf-8").splitlines()
            return codesign_calls, settings_ns, dmgbuild_args

    def test_self_signed_cert_omits_timestamp(self):
        calls, _, _ = self._run_dmg_with_fake_codesign("Fabushi Local Dev", with_dmgbuild=False)
        self.assertEqual(len(calls), 1)
        self.assertNotIn("--timestamp", calls[0])
        self.assertIn("--sign Fabushi Local Dev", calls[0])

    def test_developer_id_cert_includes_timestamp(self):
        calls, _, _ = self._run_dmg_with_fake_codesign(
            "Developer ID Application: Example Corp (TEAM123)",
            with_dmgbuild=False,
        )
        self.assertEqual(len(calls), 1)
        self.assertIn("--timestamp", calls[0])
        self.assertIn("--sign Developer ID Application: Example Corp (TEAM123)", calls[0])

    def test_styled_dmgbuild_layout_and_developer_id_signing(self):
        calls, settings, dmgbuild_args = self._run_dmg_with_fake_codesign(
            "Developer ID Application: Example Corp (TEAM123)",
            with_dmgbuild=True,
        )
        self.assertEqual(len(calls), 1)
        self.assertIn("--timestamp", calls[0])
        self.assertEqual(dmgbuild_args[0], "-s")
        self.assertEqual(dmgbuild_args[2], "Fabushi 2.1.5")
        self.assertTrue(dmgbuild_args[3].endswith("Fabushi-2.1.5-macos-arm64.dmg"))

        assert settings is not None
        self.assertEqual(settings["format"], "ULFO")
        self.assertEqual(settings["filesystem"], "HFS+")
        self.assertEqual(len(settings["files"]), 1)
        self.assertTrue(str(settings["files"][0]).endswith("Fabushi.app"))
        self.assertEqual(settings["symlinks"], {"Applications": "/Applications"})
        self.assertEqual(settings["hide_extensions"], [])
        self.assertFalse(settings["show_toolbar"])
        self.assertFalse(settings["show_sidebar"])
        self.assertFalse(settings["show_status_bar"])
        self.assertFalse(settings["show_pathbar"])
        self.assertFalse(settings["show_tab_view"])
        self.assertEqual(settings["default_view"], "icon-view")
        self.assertLess(settings["grid_spacing"], 100)
        self.assertEqual(
            settings["window_rect"],
            (package_release.DMG_WINDOW_ORIGIN, package_release.DMG_WINDOW_SIZE),
        )
        self.assertEqual(
            settings["icon_locations"],
            {
                "Fabushi.app": package_release.DMG_APP_ICON_POS,
                "Applications": package_release.DMG_APPLICATIONS_ICON_POS,
            },
        )
        self.assertTrue(Path(str(settings["background"])).is_file())
        self.assertTrue(Path(str(settings["background"])).with_name("dmg_background@2x.png").is_file())
        self.assertTrue(str(settings["icon"]).endswith("AppIcon.icns"))

    def test_require_styled_dmg_fails_without_dmgbuild(self):
        with tempfile.TemporaryDirectory(prefix="gpui_dmg_req_test_") as tmp:
            tmp_path = Path(tmp)
            app_dir = self._make_fake_app(tmp_path)
            dist_dir = tmp_path / "dist"
            dist_dir.mkdir()
            with (
                mock.patch.object(package_release.platform, "system", return_value="Darwin"),
                mock.patch.object(package_release, "resolve_dmgbuild_executable", return_value=None),
            ):
                with self.assertRaises(RuntimeError):
                    package_release.create_macos_dmg(
                        dist_dir=dist_dir,
                        app_dir=app_dir,
                        app_name="Fabushi",
                        version="2.1.5",
                        arch="arm64",
                        repo_root=REPO_ROOT,
                        require_styled_dmg=True,
                    )

    def test_hidpi_background_assets_exist_and_match_2x_geometry(self):
        bg_1x = REPO_ROOT / "scripts" / "macos" / "dmg_background.png"
        bg_2x = REPO_ROOT / "scripts" / "macos" / "dmg_background@2x.png"
        self.assertTrue(bg_1x.is_file(), f"Missing 1x DMG background: {bg_1x}")
        self.assertTrue(bg_2x.is_file(), f"Missing 2x DMG background: {bg_2x}")
        try:
            from PIL import Image
        except ImportError:
            return
        with Image.open(bg_1x) as im_1x, Image.open(bg_2x) as im_2x:
            self.assertEqual(im_1x.size, (600, 440))
            self.assertEqual(im_2x.size, (1200, 880))

    def test_windows_packager_uses_thin_cli_shim_and_omits_server_from_portable_zip(self):
        import subprocess
        import zipfile

        with tempfile.TemporaryDirectory(prefix="gpui_win_pkg_test_") as tmp:
            tmp_path = Path(tmp)
            target_dir = tmp_path / "target"
            dist_dir = tmp_path / "dist"
            target_dir.mkdir()
            (target_dir / "gpui_telegram_desktop.exe").write_bytes(b"DESKTOP_BIN")
            (target_dir / "gpui_telegram_server.exe").write_bytes(b"SERVER_BIN")
            (target_dir / "fabushi.exe").write_bytes(b"FULL_STANDALONE_CLI_BIN")
            (target_dir / "fabushi-cli-shim.exe").write_bytes(b"THIN_SHIM")
            (target_dir / "fabushi-remote-daemon.exe").write_bytes(b"DAEMON_BIN")

            ws_ver = package_release.extract_version_from_cargo(REPO_ROOT)
            res = subprocess.run(
                [
                    sys.executable,
                    str(REPO_ROOT / "scripts" / "package_windows.py"),
                    "--version",
                    ws_ver,
                    "--target-dir",
                    str(target_dir),
                    "--dist-dir",
                    str(dist_dir),
                ],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertIn("fabushi-cli-shim.exe", res.stdout)

            zip_path = dist_dir / f"Fabushi-{ws_ver}-windows-x86_64.zip"
            self.assertTrue(zip_path.is_file())
            with zipfile.ZipFile(zip_path) as zf:
                names = set(zf.namelist())
                self.assertIn("Fabushi/Fabushi.exe", names)
                self.assertIn("Fabushi/bin/fabushi.exe", names)
                self.assertIn("Fabushi/bin/fabushi-remote-daemon.exe", names)
                self.assertNotIn("Fabushi/gpui_telegram_server.exe", names)
                self.assertEqual(zf.read("Fabushi/bin/fabushi.exe"), b"THIN_SHIM")

            # Standalone CLI and server assets remain intact for GitHub Releases
            self.assertEqual(
                (dist_dir / f"fabushi-cli-v{ws_ver}-windows-x86_64.exe").read_bytes(),
                b"FULL_STANDALONE_CLI_BIN",
            )
            self.assertEqual(
                (dist_dir / f"gpui_telegram_server-v{ws_ver}-windows-x86_64.exe").read_bytes(),
                b"SERVER_BIN",
            )


    def test_beta_channel_side_by_side_bundle_identity_and_dmg_filename(self):
        app_name, bundle_id, is_beta = package_release.resolve_channel_identity("3.0.0-beta.4")
        self.assertTrue(is_beta)
        self.assertEqual(app_name, "Fabushi Beta")
        self.assertEqual(bundle_id, "com.ombhrum.fabushi.beta")
        self.assertEqual(package_release.artifact_prefix_for_app(app_name), "Fabushi")

        stable_name, stable_id, stable_beta = package_release.resolve_channel_identity("3.0.0")
        self.assertFalse(stable_beta)
        self.assertEqual(stable_name, "Fabushi")
        self.assertEqual(stable_id, "com.ombhrum.fabushi")

        with tempfile.TemporaryDirectory(prefix="gpui_beta_bundle_test_") as tmp:
            tmp_path = Path(tmp)
            dist_dir = tmp_path / "dist"
            dist_dir.mkdir()
            fake_bin = tmp_path / "gpui_telegram_desktop"
            fake_bin.write_text("#!/bin/sh\nexit 0\n")
            fake_bin.chmod(0o755)
            app_dir = package_release.build_macos_app_bundle(
                repo_root=REPO_ROOT,
                dist_dir=dist_dir,
                source_bin=fake_bin,
                binary_name="gpui_telegram_desktop",
                app_name=app_name,
                bundle_id=bundle_id,
                version="3.0.0-beta.4",
            )
            self.assertEqual(app_dir.name, "Fabushi Beta.app")
            plist = (app_dir / "Contents" / "Info.plist").read_text(encoding="utf-8")
            self.assertIn("<string>Fabushi Beta</string>", plist)
            self.assertIn("<string>com.ombhrum.fabushi.beta</string>", plist)
            self.assertIn("<string>fabushi-beta</string>", plist)
            self.assertNotIn("<string>gpui-telegram</string>", plist)

            zip_path = package_release.create_app_zip(
                dist_dir, app_dir, app_name, "3.0.0-beta.4", "arm64"
            )
            self.assertEqual(zip_path.name, "Fabushi-3.0.0-beta.4-macos-arm64.zip")


if __name__ == "__main__":
    unittest.main()
