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
                        version="2.1.1",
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
        self.assertEqual(dmgbuild_args[2], "Fabushi 2.1.1")
        self.assertTrue(dmgbuild_args[3].endswith("Fabushi-2.1.1-macos-arm64.dmg"))

        assert settings is not None
        self.assertEqual(settings["format"], "UDZO")
        self.assertEqual(settings["filesystem"], "HFS+")
        self.assertEqual(len(settings["files"]), 1)
        self.assertTrue(str(settings["files"][0]).endswith("Fabushi.app"))
        self.assertEqual(settings["symlinks"], {"Applications": "/Applications"})
        self.assertEqual(settings["hide_extensions"], ["Fabushi.app"])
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
                        version="2.1.1",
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


if __name__ == "__main__":
    unittest.main()
