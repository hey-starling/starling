#!/usr/bin/env python3
"""Offline release checks. Every external command is a fake; no keychain is read."""

import argparse
import base64
import hashlib
import importlib.util
import io
import itertools
import json
import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("peerly_sign", Path(__file__).with_name("sign-peerly.py"))
RELEASE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RELEASE)
TEAM = "TEAM123456"
IDENTITY = "A" * 40
SUBMISSION = "f59c8081-9675-41ab-98d8-2ec50bd1c746"
ORIGINAL_KEYCHAINS = ["/Users/ci/Library/Keychains/CI login.keychain-db", "/Library/Keychains/System.keychain"]


def synthetic_pem(kind="PRIVATE KEY"):
    # Generic PEM framing around deliberately invalid synthetic DER, never a real key.
    body = base64.b64encode(b"\x30synthetic key").decode()
    return "-----BEGIN {kind}-----\n{body}\n-----END {kind}-----".format(kind=kind, body=body)


class FakeTools:
    def __init__(self):
        self.calls = []
        self.identities = f'  1) {IDENTITY} "Developer ID Application: Peerly ({TEAM})"\n'
        self.notary_status = "Accepted"
        self.fail = None
        self.raise_on_import = False
        self.timeout_on_import = False
        self.temp = None
        self.entitlements = []
        self.finder_records = True

    def __call__(self, argv, **kwargs):
        assert argv[0] in ("/usr/bin/lipo", "/usr/bin/security", "/usr/bin/codesign", "/usr/bin/hdiutil",
                           "/usr/bin/osascript", "/usr/bin/xcrun", "/usr/sbin/spctl", "/usr/bin/ditto")
        argv = [Path(argv[0]).name, *argv[1:]]
        self.calls.append(argv)
        assert kwargs["stdout"] == subprocess.PIPE and kwargs["stderr"] == subprocess.PIPE
        assert kwargs["check"] is False
        assert kwargs["timeout"] == (1200 if argv[:3] == ["xcrun", "notarytool", "submit"] else 180)
        assert not any(name in kwargs["env"] for name in RELEASE.SECRET_NAMES)
        assert kwargs["env"]["PATH"] == "/usr/bin:/bin:/usr/sbin:/sbin"
        stdout = ""
        if argv[0] == "lipo":
            assert argv[2:] == ["-verify_arch", RELEASE.TARGETS[self.target]]
            assert Path(argv[1]).is_file()
        if argv[:3] == ["security", "list-keychains", "-d"] and "-s" not in argv:
            stdout = "\n".join(json.dumps(path) for path in ORIGINAL_KEYCHAINS)
        if argv[:2] == ["security", "create-keychain"]:
            self.temp = Path(argv[-1]).parent
            assert self.temp.stat().st_mode & 0o777 == 0o700
        if argv[:2] == ["security", "import"]:
            assert Path(argv[2]).stat().st_mode & 0o777 == 0o600
            if self.raise_on_import:
                raise subprocess.CalledProcessError(1, argv, output="synthetic-password", stderr="synthetic-password")
            if self.timeout_on_import:
                raise subprocess.TimeoutExpired(argv, kwargs["timeout"], output="synthetic-password", stderr="synthetic-password")
        if argv[:2] == ["security", "find-identity"]:
            stdout = self.identities
        if argv[0] == "codesign" and "--sign" in argv and not argv[-1].endswith(".dmg"):
            entitlement = Path(argv[argv.index("--entitlements") + 1])
            self.entitlements.append(plistlib.loads(entitlement.read_bytes()))
            app_or_engine = Path(argv[-1])
            if app_or_engine.is_dir():
                signature = app_or_engine / "Contents/_CodeSignature/CodeResources"
                signature.parent.mkdir()
                signature.write_bytes(b"signed app")
            else:
                with app_or_engine.open("ab") as handle:
                    handle.write(b" + signed")
        if argv[:2] == ["hdiutil", "create"]:
            folder = Path(argv[argv.index("-srcfolder") + 1])
            assert argv[argv.index("-format") + 1] == "UDRW"
            assert sorted(path.name for path in folder.iterdir()) == [".background", "Applications", "Starling.app"]
            assert (folder / "Applications").readlink() == Path("/Applications")
            assert (folder / "Starling.app/Contents/_CodeSignature/CodeResources").is_file()
            assert (folder / ".background/background.tiff").read_bytes() == RELEASE.PACKAGER.BACKGROUND.read_bytes()
            Path(argv[-1]).write_bytes(b"writable fake dmg")
        if argv[:2] == ["hdiutil", "attach"]:
            assert Path(argv[2]).read_bytes() == b"writable fake dmg" and "-readwrite" in argv
            Path(argv[argv.index("-mountpoint") + 1]).mkdir()
        if argv[0] == "osascript":
            # Finder lays out the mounted volume and records it there.
            assert argv[1:3] == ["-e", RELEASE.PACKAGER.LAYOUT] and len(argv) == 4 and Path(argv[3]).is_dir()
            if self.finder_records:
                (Path(argv[3]) / ".DS_Store").write_bytes(b"window layout")
        if argv[:2] == ["hdiutil", "convert"]:
            assert Path(argv[2]).read_bytes() == b"writable fake dmg"
            assert argv[argv.index("-format") + 1] == "UDZO"
            Path(argv[argv.index("-o") + 1]).write_bytes(b"signed fake dmg")
        if argv[:3] == ["xcrun", "notarytool", "submit"]:
            if "--key" in argv:
                assert Path(argv[argv.index("--key") + 1]).stat().st_mode & 0o777 == 0o600
            else:
                assert "--apple-id" in argv and "--team-id" in argv and "--password" in argv
            stdout = json.dumps({"status": self.notary_status, "id": SUBMISSION})
        if argv[:3] == ["xcrun", "stapler", "staple"]:
            stapled = Path(argv[-1])
            # An app takes its ticket inside its bundle.
            with (stapled / "Contents/_CodeSignature/CodeResources" if stapled.is_dir() else stapled).open("ab") as file:
                file.write(b" + stapled ticket")
        if argv[:2] == ["ditto", "-c"]:
            app = Path(argv[-2])
            Path(argv[-1]).write_bytes(b"zipped " + (app / "Contents/_CodeSignature/CodeResources").read_bytes())
        failed = self.fail and self.fail(argv)
        return subprocess.CompletedProcess(argv, 1 if failed else 0, stdout, "synthetic-password")


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="peerly-release-test-")
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.app = self.root / "input with spaces/Starling.app"
        (self.app / "Contents/MacOS").mkdir(parents=True)
        (self.app / "Contents/Resources").mkdir()
        self.info = self.app / "Contents/Info.plist"
        self.plist = {
            "CFBundleName": "Starling", "CFBundleDisplayName": "Starling", "CFBundleIdentifier": RELEASE.APP_ID,
            "CFBundleExecutable": "Starling", "CFBundlePackageType": "APPL", "CFBundleShortVersionString": "1.2.3",
            "CFBundleVersion": "1.2.3fc1", "StarlingReleaseVersion": "1.2.3-rc.1", "LSMinimumSystemVersion": "12.0",
            "NSPrincipalClass": "NSApplication", "NSLocalNetworkUsageDescription": "local peers",
            "NSAppleEventsUsageDescription": "locate original terminal",
        }
        self.info.write_bytes(plistlib.dumps(self.plist))
        for relative in ("Contents/MacOS/Starling", "Contents/Resources/starling"):
            executable = self.app / relative
            executable.write_bytes(b"synthetic executable; never run")
            executable.chmod(0o755)
        self.output = self.root / "release"
        self.args = argparse.Namespace(app=str(self.app), target="aarch64-apple-darwin", version="1.2.3-rc.1", output=str(self.output))
        self.env = {
            "CI": "true", "PEERLY_MACOS_CSC_LINK": base64.b64encode(b"synthetic p12").decode(),
            # Synthetic password used only by mocked tools.
            "PEERLY_MACOS_P12_PASSWORD": "synthetic-password", "PEERLY_APPLE_TEAM_ID": TEAM,  # pragma: allowlist secret
            "APPLE_API_KEY": synthetic_pem(),
            "APPLE_API_KEY_ID": "KEY1234567", "APPLE_API_ISSUER": "5f01df53-c2aa-4aca-a96b-4c1e53407af6",
        }
        self.tools = FakeTools()
        self.tools.target = self.args.target
        self.host_platform = sys.platform
        for patcher in (patch.object(RELEASE, "sys", SimpleNamespace(platform="darwin", stderr=sys.stderr)),
                        patch.object(RELEASE.subprocess, "run", self.tools), patch.dict(os.environ, self.env, clear=True)):
            patcher.start()
            self.addCleanup(patcher.stop)

    def release(self):
        return RELEASE.release(self.args, self.env)

    def input_snapshot(self):
        return {path.relative_to(self.app).as_posix(): (path.stat().st_mode, path.read_bytes())
                for path in self.app.rglob("*") if path.is_file()}

    def assert_cleaned(self):
        self.assertIsNotNone(self.tools.temp)
        self.assertFalse(self.tools.temp.exists())
        self.assertEqual(self.tools.calls[-2], ["security", "list-keychains", "-d", "user", "-s", *ORIGINAL_KEYCHAINS])
        self.assertEqual(self.tools.calls[-1][:2], ["security", "delete-keychain"])

    def test_missing_and_invalid_credentials_fail_before_keychain_access(self):
        for key in RELEASE.SIGN_SECRET_NAMES + RELEASE.API_KEY_SECRET_NAMES:
            with self.subTest(missing=key):
                env = self.env.copy()
                del env[key]
                with self.assertRaises(RELEASE.ReleaseError):
                    RELEASE.release(self.args, env)
        for key, value in (("PEERLY_APPLE_TEAM_ID", "wrong"), ("APPLE_API_KEY_ID", "wrong"),
                           ("APPLE_API_ISSUER", "not-a-uuid"), ("PEERLY_MACOS_CSC_LINK", "not base64!"),
                           ("APPLE_API_KEY", "not raw PEM")):
            with self.subTest(invalid=key):
                env = dict(self.env, **{key: value})
                with self.assertRaises(RELEASE.ReleaseError):
                    RELEASE.release(self.args, env)
        self.assertTrue(all(call[0] == "lipo" for call in self.tools.calls))
        self.assertFalse(self.output.exists())

    def test_refuses_local_signing(self):
        with self.assertRaisesRegex(RELEASE.ReleaseError, "macOS CI"):
            RELEASE.release(self.args, dict(self.env, CI="false"))
        self.assertEqual(self.tools.calls, [])

    def test_wrong_team_and_ambiguous_identity_cleanup_without_building(self):
        for identities in (
            f'  1) {IDENTITY} "Developer ID Application: Other (OTHER12345)"\n',
            f'  1) {IDENTITY} "Peerly self-signed ({TEAM})"\n',
            self.tools.identities + f'  2) {"B" * 40} "Developer ID Application: Another ({TEAM})"\n',
        ):
            with self.subTest(identities=identities):
                self.tools.calls.clear()
                self.tools.identities = identities
                with self.assertRaisesRegex(RELEASE.ReleaseError, "exactly one valid Developer ID"):
                    self.release()
                self.assert_cleaned()
                self.assertFalse(any(call[0] in ("codesign", "hdiutil") for call in self.tools.calls))
        self.assertFalse(self.output.exists())

    def test_rejected_notarization_never_staples_or_exposes_artifacts(self):
        self.tools.notary_status = "Invalid"
        with self.assertRaisesRegex(RELEASE.ReleaseError, "not Accepted"):
            self.release()
        self.assert_cleaned()
        self.assertFalse(any(call[:2] == ["xcrun", "stapler"] for call in self.tools.calls))
        self.assertFalse(self.output.exists())

    def test_sign_verify_notarize_staple_assess_order_and_final_hash(self):
        before = self.input_snapshot()
        dmg = self.release()
        calls = self.tools.calls
        steps = []
        for call in calls:
            if call[0] in ("hdiutil", "osascript"):
                steps.append(" ".join(call[:2]))
            elif call[0] == "codesign":
                label = "engine" if call[-1].endswith("starling") else "app" if call[-1].endswith(".app") else "launcher" if call[-1].endswith("/Starling") else "dmg"
                steps.append(("sign " if "--sign" in call else "verify ") + label)
            elif call[0] in ("xcrun", "spctl"):
                steps.append(" ".join(call[:3]))
            elif call[0] == "ditto":
                steps.append("zip app")
        self.assertEqual(steps, ["sign engine", "verify engine", "sign app", "verify app", "verify launcher",
                                 "hdiutil create", "hdiutil attach", "osascript -e", "hdiutil detach", "hdiutil convert",
                                 "sign dmg", "verify dmg",
                                 "xcrun notarytool submit", "xcrun stapler staple", "xcrun stapler validate",
                                 "xcrun stapler staple", "xcrun stapler validate", "spctl --assess --type", "spctl --assess --type",
                                 "zip app"])
        staples = [call[-1] for call in calls if call[:2] == ["xcrun", "stapler"]]
        self.assertTrue(staples[0].endswith(".dmg") and staples[2].endswith("Starling.app"), staples)
        for call in (call for call in calls if call[0] == "codesign" and "--sign" in call):
            self.assertIn("--timestamp", call)
            self.assertIn("--keychain", call)
            self.assertNotIn("--deep", call)
            if not call[-1].endswith(".dmg"):
                self.assertLess(call.index("--sign"), call.index("--options"))
                self.assertEqual(call[call.index("--options") + 1], "runtime")
                self.assertIn("--entitlements", call)
        for call in (call for call in calls if call[0] == "codesign" and "--verify" in call):
            self.assertTrue(call[call.index("-R") + 1].startswith("=anchor apple generic"))
            self.assertIn(TEAM, call[call.index("-R") + 1])
        digest = hashlib.sha256(b"signed fake dmg + stapled ticket").hexdigest()
        self.assertEqual(dmg.with_name(dmg.name + ".sha256").read_text(), f"{digest}  {dmg.name}\n")
        metadata = json.loads(dmg.with_name(dmg.name + ".signing.json").read_text())
        self.assertEqual(metadata["sha256"], digest)
        self.assertEqual(metadata["notarization_id"], SUBMISSION)
        self.assertEqual(metadata["bundle_id"], "com.starling.app")
        self.assertEqual(metadata["engine_id"], "com.starling.app.engine")
        # Peerly's updates: the stapled app, zipped, with its own checksum.
        update = dmg.with_name("Starling-1.2.3-rc.1-aarch64-apple-darwin.zip")
        zipped = hashlib.sha256(update.read_bytes()).hexdigest()
        self.assertEqual(update.read_bytes(), b"zipped signed app + stapled ticket")
        self.assertEqual(update.with_name(update.name + ".sha256").read_text(), f"{zipped}  {update.name}\n")
        self.assertEqual(metadata["zip_sha256"], zipped)
        self.assertFalse(list(self.output.glob("*.cert")) + list(self.output.glob("*.status")))
        self.assertEqual(len(list(self.output.iterdir())), 5)
        self.assertEqual(self.input_snapshot(), before)
        self.assert_cleaned()

    def test_dmg_window_failure_unmounts_restores_keychains_and_stops_publication(self):
        clock = itertools.count(0, 5)
        for case in ("Finder fails", "Finder records nothing"):
            with self.subTest(case=case):
                self.tools.calls.clear()
                self.tools.fail = (lambda call: call[0] == "osascript") if case == "Finder fails" else None
                self.tools.finder_records = case != "Finder records nothing"
                with patch.object(RELEASE.PACKAGER, "time", SimpleNamespace(monotonic=lambda: next(clock), sleep=lambda _: None)), \
                        self.assertRaisesRegex(RELEASE.ReleaseError, "build DMG failed"):
                    self.release()
                calls = [call[:2] for call in self.tools.calls]
                self.assertEqual(calls[calls.index(["osascript", "-e"]) + 1], ["hdiutil", "detach"])
                self.assertNotIn(["hdiutil", "convert"], calls)
                self.assert_cleaned()
                self.assertFalse(self.output.exists())

    def test_icon_comes_with_cfbundleiconfile(self):
        icon = self.app / RELEASE.APP_ICON
        image = b"ic12" + (16).to_bytes(4, "big") + b"synthic!"
        icon.write_bytes(b"icns" + (8 + len(image)).to_bytes(4, "big") + image)
        self.info.write_bytes(plistlib.dumps(dict(self.plist, CFBundleIconFile="Starling")))
        self.assertEqual(RELEASE.validate_app(self.app, self.args.version, self.args.target), self.app.resolve())
        self.assertTrue(self.release().is_file())
        accepted = icon.read_bytes()
        for case, data, plist in (
            ("icon without key", accepted, self.plist),
            ("another icon name", accepted, dict(self.plist, CFBundleIconFile="Other")),
            ("not icns", b"\x89PNG" + accepted[4:], dict(self.plist, CFBundleIconFile="Starling")),
            ("wrong length", accepted + b"payload", dict(self.plist, CFBundleIconFile="Starling")),
            ("too large", b"icns" + (5 << 20).to_bytes(4, "big") + bytes((5 << 20) - 8), dict(self.plist, CFBundleIconFile="Starling")),
            ("key without icon", None, dict(self.plist, CFBundleIconFile="Starling")),
        ):
            with self.subTest(case=case):
                self.tools.calls.clear()
                icon.unlink(missing_ok=True)
                if data is not None:
                    icon.write_bytes(data)
                self.info.write_bytes(plistlib.dumps(plist))
                with self.assertRaisesRegex(RELEASE.ReleaseError, "app icon"):
                    RELEASE.validate_app(self.app, self.args.version, self.args.target)
                self.assertEqual(self.tools.calls, [])

    def test_every_external_failure_restores_keychains_and_stops_publication(self):
        for prefix in (["security", "import"], ["codesign", "--force"], ["hdiutil", "convert"], ["xcrun", "stapler", "validate"],
                       ["spctl", "--assess"]):
            with self.subTest(prefix=prefix):
                self.tools.calls.clear()
                self.tools.fail = lambda call: call[:len(prefix)] == prefix
                with self.assertRaises(RELEASE.ReleaseError):
                    self.release()
                self.assert_cleaned()
                self.assertFalse(self.output.exists())

    def test_error_output_cannot_leak_password_or_called_process_argv(self):
        self.tools.raise_on_import = True
        stderr = io.StringIO()
        with patch.object(RELEASE.sys, "stderr", stderr):
            result = RELEASE.main(["--app", str(self.app), "--target", self.args.target,
                                   "--version", self.args.version, "--output", str(self.output)])
        self.assertEqual(result, 1)
        self.assertIn("import Developer ID certificate could not run", stderr.getvalue())
        for secret in (self.env["PEERLY_MACOS_P12_PASSWORD"], self.env["PEERLY_MACOS_CSC_LINK"], self.env["APPLE_API_KEY"]):
            self.assertNotIn(secret, stderr.getvalue())
        self.assert_cleaned()

    def test_cleanup_failure_still_attempts_delete_and_prevents_publication(self):
        self.tools.fail = lambda call: call == ["security", "list-keychains", "-d", "user", "-s", *ORIGINAL_KEYCHAINS]
        with self.assertRaisesRegex(RELEASE.ReleaseError, "cleanup failed"):
            self.release()
        self.assert_cleaned()
        self.assertFalse(self.output.exists())

    def test_tool_timeout_is_sanitized_and_still_cleans_up_the_keychain(self):
        self.tools.timeout_on_import = True
        stderr = io.StringIO()
        with patch.object(RELEASE.sys, "stderr", stderr):
            result = RELEASE.main(["--app", str(self.app), "--target", self.args.target,
                                   "--version", self.args.version, "--output", str(self.output)])
        self.assertEqual(result, 1)
        self.assertEqual(stderr.getvalue(), "peerly-sign: import Developer ID certificate could not run\n")
        self.assertNotIn("synthetic-password", stderr.getvalue())
        self.assert_cleaned()
        self.assertFalse(self.output.exists())

    def test_entitlements_only_enable_apple_events(self):
        self.release()
        self.assertEqual(self.tools.entitlements, [{"com.apple.security.automation.apple-events": True}] * 2)

    def test_certificate_link_accepts_base64_and_local_files_without_modifying_them(self):
        self.assertEqual(sys.platform, self.host_platform)
        encoded = self.env["PEERLY_MACOS_CSC_LINK"]
        data = base64.b64decode(encoded)
        certificate = self.root / "certificate with spaces.p12"
        certificate.write_bytes(data)
        certificate.chmod(0o400)
        for value in (encoded, "data:application/x-pkcs12;base64," + encoded, str(certificate), certificate.as_uri()):
            with self.subTest(kind=value[:8]):
                self.assertEqual(RELEASE.certificate_bytes(value), data)
        self.assertEqual(certificate.read_bytes(), data)
        self.assertEqual(certificate.stat().st_mode & 0o777, 0o400)
        for value in ("https://example.invalid/certificate.p12", "http://example.invalid/key", "file://remote/cert.p12",
                      "file:///missing/cert.p12", "data:text/plain;base64," + encoded, "!"):
            with self.subTest(rejected=value):
                with self.assertRaises(RELEASE.ReleaseError):
                    RELEASE.certificate_bytes(value)
        self.assertEqual(self.tools.calls, [])

    def test_bundle_identity_version_and_dangerous_info_keys_fail_before_keychain_access(self):
        for field, value in (("CFBundleIdentifier", "com.other.app"), ("CFBundleExecutable", "../../evil"),
                             ("CFBundleVersion", "1.2.3"), ("NSPrincipalClass", "Unexpected"),
                             ("LSEnvironment", {"DYLD_INSERT_LIBRARIES": "evil.dylib"}),
                             ("CFBundleURLTypes", [{"CFBundleURLSchemes": ["http", "codex"]}])):
            with self.subTest(field=field):
                self.info.write_bytes(plistlib.dumps(dict(self.plist, **{field: value})))
                with self.assertRaises(RELEASE.ReleaseError):
                    self.release()
                self.assertEqual(self.tools.calls, [])
        self.info.write_bytes(plistlib.dumps(self.plist))
        self.assertFalse(self.output.exists())

    def test_links_plugins_special_files_and_privileged_permissions_are_rejected(self):
        engine = self.app / "Contents/Resources/starling"
        content = engine.read_bytes()
        outside = self.root / "synthetic outside engine"
        outside.write_bytes(content)
        engine.unlink()
        engine.symlink_to(outside)
        with self.assertRaises(RELEASE.ReleaseError):
            self.release()
        engine.unlink()
        engine.write_bytes(content)
        engine.chmod(0o755)
        extra = self.app / "Contents/Resources/extra.sh"
        extra.write_text("must never run")
        with self.assertRaises(RELEASE.ReleaseError):
            self.release()
        extra.unlink()
        plugin = self.app / "Contents/PlugIns"
        plugin.mkdir()
        with self.assertRaises(RELEASE.ReleaseError):
            self.release()
        plugin.rmdir()
        hardlink = self.root / "hardlinked engine"
        os.link(engine, hardlink)
        with self.assertRaises(RELEASE.ReleaseError):
            self.release()
        hardlink.unlink()
        # Sandboxed macOS may strip setuid bits on chmod. Model the lstat result
        # instead of creating a privileged executable for a validation test.
        original_lstat = Path.lstat
        unsafe_engine = engine.resolve()
        def unsafe_lstat(path, *args, **kwargs):
            metadata = original_lstat(path, *args, **kwargs)
            if path == unsafe_engine:
                fields = list(metadata)
                fields[0] |= 0o4000
                return os.stat_result(fields)
            return metadata
        with patch.object(Path, "lstat", unsafe_lstat), self.assertRaises(RELEASE.ReleaseError):
            self.release()
        os.mkfifo(extra)
        with self.assertRaises(RELEASE.ReleaseError):
            self.release()
        extra.unlink()
        self.assertEqual(self.tools.calls, [])
        self.assertFalse(self.output.exists())

    def test_target_architecture_is_checked_for_both_executables_without_running_them(self):
        for target in RELEASE.TARGETS:
            self.tools.target = target
            self.tools.calls.clear()
            self.assertEqual(RELEASE.validate_app(self.app, self.args.version, target), self.app.resolve())
            self.assertEqual(len(self.tools.calls), 2)
            self.assertTrue(all(call[0] == "lipo" for call in self.tools.calls))
        self.tools.target = self.args.target
        self.tools.fail = lambda call: call[0] == "lipo"
        with self.assertRaisesRegex(RELEASE.ReleaseError, "verify app architecture failed"):
            self.release()
        self.assertFalse(any(call[0] == "security" for call in self.tools.calls))
        self.assertFalse(self.output.exists())

    def test_input_app_and_output_conflicts_are_never_overwritten(self):
        before = self.input_snapshot()
        self.args.output = str(self.app / "signed")
        with self.assertRaisesRegex(RELEASE.ReleaseError, "inside the input app"):
            self.release()
        self.args.output = str(self.output)
        self.output.mkdir()
        destination = self.output / f"Starling-{self.args.version}-{self.args.target}.dmg"
        destination.write_bytes(b"existing release")
        with self.assertRaisesRegex(RELEASE.ReleaseError, "already exists"):
            self.release()
        self.assertEqual(destination.read_bytes(), b"existing release")
        self.assertEqual(self.input_snapshot(), before)
        self.assertFalse(any(call[0] == "security" for call in self.tools.calls))

    def test_apple_id_notarization_succeeds_without_api_key(self):
        for name in RELEASE.API_KEY_SECRET_NAMES:
            self.env.pop(name, None)
        self.env["PEERLY_APPLE_ID"] = "release@moclaw.example"
        self.env["PEERLY_APPLE_PASSWORD"] = "app-specific-password"
        self.release()
        submit = [call for call in self.tools.calls if call[:3] == ["xcrun", "notarytool", "submit"]]
        self.assertEqual(len(submit), 1)
        self.assertIn("--apple-id", submit[0])
        self.assertIn("release@moclaw.example", submit[0])
        self.assertIn("--team-id", submit[0])
        self.assertIn(TEAM, submit[0])
        self.assertNotIn("--key", submit[0])
        self.assertTrue((self.output / f"Starling-{self.args.version}-{self.args.target}.dmg").is_file())

    def test_missing_all_or_partial_apple_id_notarization_credentials_fail(self):
        for name in RELEASE.API_KEY_SECRET_NAMES:
            self.env.pop(name, None)
        with self.assertRaisesRegex(RELEASE.ReleaseError, "notarization credentials"):
            self.release()
        self.env["PEERLY_APPLE_ID"] = "release@moclaw.example"
        with self.assertRaisesRegex(RELEASE.ReleaseError, "PEERLY_APPLE_PASSWORD"):
            self.release()


if __name__ == "__main__":
    unittest.main()
