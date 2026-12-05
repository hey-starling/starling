#!/usr/bin/env python3
"""Release source and publication checks; no GitHub writes or signing commands."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest
import zipfile
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("release_control", Path(__file__).with_name("release-control.py"))
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)
SHA = "1" * 40
TEAM = "ABCDE12345"
WORKFLOW_ENV = {"GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_REF": "refs/heads/main",
                "GITHUB_SHA": SHA, "GITHUB_REPOSITORY": "hey-starling/starling", "GITHUB_RUN_ID": "123",
                "GITHUB_RUN_ATTEMPT": "1"}


def completed(args=(), stdout="", returncode=0):
    return subprocess.CompletedProcess(args, returncode, stdout, "")


def unsigned_app(root):
    source = root / "release-source.json"
    release.source_plan({"sha": SHA, "version": "1.2.3", "tag": ""}, source)
    app = root / "Starling.app"
    for name in ("Info.plist", "MacOS/Starling", "Resources/starling"):
        path = app / "Contents" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"synthetic unsigned app file")
        path.chmod(0o644 if name == "Info.plist" else 0o755)
    folder = root / "unsigned"
    release.prepare_app(app, source, release.MACOS[0], folder)
    return folder, source


def write_assets(folder, version):
    for name in release.assets_for(version):
        (folder / name).write_bytes(b"test artifact")
    (folder / "install.sh").write_text(f'release_cert="{release.CLI_SIGNING_CERT}"\n')
    for path in folder.iterdir():
        if path.name.endswith((".tar.gz", ".zip", ".dmg")):
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            (folder / (path.name + ".sha256")).write_text(f"{digest}  {path.name}\n")
    for target in release.MACOS:
        name = f"Starling-{version}-{target}.dmg"
        metadata = {"product": "Starling", "version": version, "target": target,
                    "bundle_id": "com.starling.app", "engine_id": "com.starling.app.engine",
                    "team_id": TEAM, "notarization_id": "11111111-1111-4111-8111-111111111111",
                    "sha256": hashlib.sha256((folder / name).read_bytes()).hexdigest(),
                    "zip_sha256": hashlib.sha256((folder / f"Starling-{version}-{target}.zip").read_bytes()).hexdigest()}
        (folder / (name + ".signing.json")).write_text(json.dumps(metadata))


class ReleaseTests(unittest.TestCase):
    def test_same_run_app_round_trip_and_source_target_digest_binding(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, WORKFLOW_ENV, clear=True):
            root = Path(tmp)
            folder, source = unsigned_app(root)
            output = root / "input"
            release.unpack_app(folder, source, release.MACOS[0], "1.2.3", SHA, output)
            launcher = output / "Starling.app/Contents/MacOS/Starling"
            self.assertEqual(launcher.read_bytes(), b"synthetic unsigned app file")
            self.assertEqual(stat.S_IMODE(launcher.stat().st_mode), 0o755)
            self.assertEqual(stat.S_IMODE((output / "Starling.app/Contents/Info.plist").stat().st_mode), 0o644)
            with self.assertRaisesRegex(release.ReleaseError, "already exists"):
                release.unpack_app(folder, source, release.MACOS[0], "1.2.3", SHA, output)
            manifest = folder / "source.json"
            record = json.loads(manifest.read_text())
            for field, value in (("target", release.MACOS[1]), ("app_sha256", "0" * 64),
                                 ("source", {**record["source"], "run_id": 124})):
                with self.subTest(field=field):
                    manifest.write_text(json.dumps({**record, field: value}))
                    with self.assertRaisesRegex(release.ReleaseError, "source, target or checksum mismatch"):
                        release.unpack_app(folder, source, release.MACOS[0], "1.2.3", SHA, root / "rejected")
                    self.assertFalse((root / "rejected").exists())
            manifest.write_text(json.dumps(record))
            for field, value in (("GITHUB_RUN_ID", "124"), ("GITHUB_RUN_ATTEMPT", "2"),
                                 ("GITHUB_SHA", "2" * 40), ("GITHUB_REPOSITORY", "other/reason")):
                with self.subTest(field=field), patch.dict(os.environ, {field: value}):
                    with self.assertRaisesRegex(release.ReleaseError, "validated run"):
                        release.unpack_app(folder, source, release.MACOS[0], "1.2.3", SHA, root / "rejected")
            for version, sha in (("1.2.4", SHA), ("1.2.3", "2" * 40)):
                with self.assertRaisesRegex(release.ReleaseError, "validated run"):
                    release.unpack_app(folder, source, release.MACOS[0], version, sha, root / "rejected")

    def test_unsigned_app_zip_rejects_traversal_links_duplicates_and_plugins(self):
        launcher = "Starling.app/Contents/MacOS/Starling"
        for name, mode, duplicate in (("../outside", stat.S_IFREG | 0o644, False),
                                      ("Starling.app/Contents/Resources/extra-plugin", stat.S_IFREG | 0o644, False),
                                      (launcher, stat.S_IFLNK | 0o777, False),
                                      (launcher, stat.S_IFREG | 0o4755, False),
                                      (launcher, stat.S_IFREG | 0o755, True),
                                      ("Starling.app/Contents/Resources/REASON-network", stat.S_IFREG | 0o755, False)):
            with self.subTest(name=name, mode=mode, duplicate=duplicate), tempfile.TemporaryDirectory() as tmp:
                with patch.dict(os.environ, WORKFLOW_ENV, clear=True):
                    root = Path(tmp)
                    folder, source = unsigned_app(root)
                    archive = folder / "Starling.app.zip"
                    with zipfile.ZipFile(archive) as bundle:
                        entries = [(entry, bundle.read(entry)) for entry in bundle.infolist()]
                    with zipfile.ZipFile(archive, "w") as bundle:
                        for entry, data in entries:
                            if name == launcher and not duplicate and entry.filename == launcher:
                                entry.external_attr = mode << 16
                            bundle.writestr(entry, data)
                        if duplicate or name != launcher:
                            entry = zipfile.ZipInfo(name)
                            entry.external_attr = mode << 16
                            if duplicate:
                                with self.assertWarnsRegex(UserWarning, "Duplicate name"):
                                    bundle.writestr(entry, b"unsafe")
                            else:
                                bundle.writestr(entry, b"unsafe")
                    manifest = folder / "source.json"
                    record = json.loads(manifest.read_text())
                    record["app_sha256"] = hashlib.sha256(archive.read_bytes()).hexdigest()
                    manifest.write_text(json.dumps(record))
                    with self.assertRaisesRegex(release.ReleaseError, "unsafe unsigned app archive"):
                        release.unpack_app(folder, source, release.MACOS[0], "1.2.3", SHA, root / "rejected")
                    self.assertFalse((root / "rejected").exists())
                    self.assertFalse((root / "outside").exists())

    def test_manual_snapshot_uses_frozen_main_commit_and_cannot_publish(self):
        def git(*args, **kwargs):
            if args[1] == "merge-base":
                return completed(returncode=0)
            if args[-1].endswith(":Cargo.toml"):
                return completed(stdout='[package]\nname="reason-network"\nversion="1.2.3"\n')
            return completed(stdout='[[package]]\nname="reason-network"\nversion="1.2.3"\n')
        env = {"GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_REF": "refs/heads/main",
               "GITHUB_SHA": SHA, "GITHUB_REPOSITORY": "hey-starling/starling", "GITHUB_RUN_ID": "123",
               "GITHUB_RUN_ATTEMPT": "1"}
        with patch.object(release, "run", side_effect=git), patch.dict(os.environ, env, clear=True):
            values = release.validate("")
            self.assertEqual((values["sha"], values["version"], values["publish"]), (SHA, "1.2.3", "false"))
            with self.assertRaises(release.ReleaseError):
                release.validate("", publish=True)
            with tempfile.TemporaryDirectory() as tmp:
                plan = Path(tmp) / "source.json"
                source = release.source_plan(values, plan)
                self.assertEqual(source["run_attempt"], 1)
                self.assertEqual(source["source_sha"], source["workflow_sha"])
                self.assertEqual(source, json.loads(plan.read_text()))
            for key, value in (("GITHUB_EVENT_NAME", "push"), ("GITHUB_REF", "refs/heads/other")):
                with patch.dict(os.environ, {key: value}), self.assertRaises(release.ReleaseError):
                    release.validate("")
            with patch.dict(os.environ, {"GITHUB_RUN_ATTEMPT": "2"}), self.assertRaisesRegex(release.ReleaseError, "new workflow run"):
                release.validate("")

    def test_unsigned_app_preserves_executable_mode_and_freezes_archive_digest(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app = root / "Starling.app"
            launcher = app / "Contents/MacOS/Starling"
            launcher.parent.mkdir(parents=True)
            launcher.write_bytes(b"synthetic launcher")
            launcher.chmod(0o755)
            source = root / "source.json"
            source.write_text('{"version":"1.2.3"}')
            output = root / "unsigned"
            release.prepare_app(app, source, release.MACOS[0], output)
            archive = output / "Starling.app.zip"
            manifest = json.loads((output / "source.json").read_text())
            self.assertEqual(manifest["app_sha256"], hashlib.sha256(archive.read_bytes()).hexdigest())
            with zipfile.ZipFile(archive) as bundle:
                info = bundle.getinfo("Starling.app/Contents/MacOS/Starling")
                self.assertEqual((info.external_attr >> 16) & 0o777, 0o755)
                self.assertEqual(bundle.read(info), launcher.read_bytes())
            (app / "outside").symlink_to(source)
            with self.assertRaises(release.ReleaseError):
                release.prepare_app(app, source, release.MACOS[0], root / "unsafe")

    def test_both_legacy_cli_certificates_are_required_and_the_installer_keeps_the_pin(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            installer = folder / "install.sh"
            installer.write_text('release_cert=""\n')
            for target in release.MACOS:
                (folder / (target + ".cert")).write_text(release.CLI_SIGNING_CERT)
                (folder / (target + ".status")).write_text("signed\n")
            release.pin_installer(installer, folder)
            release.check_installer_pin(installer)
            cert = folder / (release.MACOS[0] + ".cert")
            cert.unlink()
            with self.assertRaises(release.ReleaseError):
                release.pin_installer(installer, folder)
            cert.write_text("0" * 40)
            with self.assertRaises(release.ReleaseError):
                release.pin_installer(installer, folder)

    def test_developer_id_team_signed_cli_stays_unpinned_and_requires_consistent_team(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            installer = folder / "install.sh"
            installer.write_text('release_cert=""\n')
            for target in release.MACOS:
                (folder / (target + ".team")).write_text(TEAM + "\n")
                (folder / (target + ".status")).write_text("signed\n")
            release.pin_installer(installer, folder)
            self.assertEqual(installer.read_text(), 'release_cert=""\n')
            release.check_installer_pin(installer)

            assets = folder / "assets"
            assets.mkdir()
            write_assets(assets, "1.2.3")
            (assets / "install.sh").write_text('release_cert=""\n')
            self.assertEqual(len(release.check_assets(assets, "1.2.3")), len(release.assets_for("1.2.3")))

            (assets / "install.sh").write_text('release_cert="' + "0" * 40 + '"\n')
            with self.assertRaises(release.ReleaseError):
                release.check_assets(assets, "1.2.3")

            team_file = folder / (release.MACOS[0] + ".team")
            team_file.write_text("DIFFERENT1\n")
            with self.assertRaises(release.ReleaseError):
                release.pin_installer(installer, folder)

            team_file.write_text("invalid\n")
            with self.assertRaises(release.ReleaseError):
                release.pin_installer(installer, folder)

            team_file.unlink()
            with self.assertRaises(release.ReleaseError):
                release.pin_installer(installer, folder)

            (folder / (release.MACOS[0] + ".cert")).write_text(release.CLI_SIGNING_CERT)
            with self.assertRaises(release.ReleaseError):
                release.pin_installer(installer, folder)

    def test_tag_version_and_trusted_main_are_required_before_credentials(self):
        def git(*args, **kwargs):
            if args[1] == "rev-parse":
                return completed(stdout=SHA)
            if args[1] == "merge-base":
                return completed(returncode=0)
            if args[-1].endswith(":Cargo.toml"):
                return completed(stdout='[package]\nname="reason-network"\nversion="1.2.3"\n')
            return completed(stdout='[[package]]\nname="reason-network"\nversion="1.2.3"\n')
        with patch.object(release, "run", side_effect=git), patch.dict(os.environ, {}, clear=True):
            self.assertEqual(release.validate("v1.2.3")["sha"], SHA)
            with self.assertRaises(release.ReleaseError):
                release.validate("v1.2.4")
            for tag in ("v1.2", "v1.2.3;echo injected", "main", "v1.2.3-beta.1"):
                with self.assertRaises(release.ReleaseError):
                    release.validate(tag)
            with patch.dict(os.environ, {"GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_REF": "refs/heads/feature"}):
                with self.assertRaises(release.ReleaseError):
                    release.validate("v1.2.3")
            def untrusted(*args, **kwargs):
                return completed(stdout=SHA, returncode=1 if args[1] == "merge-base" else 0)
            with patch.object(release, "run", side_effect=untrusted), self.assertRaises(release.ReleaseError):
                release.validate("v1.2.3")

    def test_artifacts_require_final_checksums_and_matching_signed_identities(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            write_assets(folder, "1.2.3")
            self.assertEqual(len(release.check_assets(folder, "1.2.3")), len(release.assets_for("1.2.3")))
            dmg = folder / "Starling-1.2.3-aarch64-apple-darwin.dmg"
            dmg.write_bytes(b"changed after signing")
            with self.assertRaises(release.ReleaseError):
                release.check_assets(folder, "1.2.3")
            write_assets(folder, "1.2.3")
            metadata = folder / (dmg.name + ".signing.json")
            record = json.loads(metadata.read_text())
            record["team_id"] = "DIFFERENT1"
            metadata.write_text(json.dumps(record))
            with self.assertRaises(release.ReleaseError):
                release.check_assets(folder, "1.2.3")
            write_assets(folder, "1.2.3")
            metadata.unlink()
            with self.assertRaises(release.ReleaseError):
                release.check_assets(folder, "1.2.3")
            # An update zip swapped for another with a checksum of its own: not the one Peerly's signing step made.
            write_assets(folder, "1.2.3")
            update = folder / "Starling-1.2.3-aarch64-apple-darwin.zip"
            update.write_bytes(b"another app")
            (folder / (update.name + ".sha256")).write_text(f"{hashlib.sha256(b'another app').hexdigest()}  {update.name}\n")
            with self.assertRaisesRegex(release.ReleaseError, "checksum mismatch: Starling-1.2.3-aarch64-apple-darwin.zip"):
                release.check_assets(folder, "1.2.3")
            write_assets(folder, "1.2.3")
            update.unlink()
            with self.assertRaisesRegex(release.ReleaseError, "missing or invalid release asset"):
                release.check_assets(folder, "1.2.3")

    def test_all_assets_are_uploaded_to_a_draft_before_any_release_is_published(self):
        for version in ("1.2.3", "1.2.3-rc.1"):
            with self.subTest(version=version), tempfile.TemporaryDirectory() as tmp:
                folder = Path(tmp)
                write_assets(folder, version)
                calls = []
                def gh(*args, **kwargs):
                    calls.append(args)
                    return completed(returncode=1 if args[1:3] == ("release", "view") else 0)
                with patch.object(release, "run", side_effect=gh), patch.object(release, "remote_sha", return_value=SHA):
                    release.publish("v" + version, SHA, folder, "hey-starling/starling")
                create = next(i for i, call in enumerate(calls) if call[1:3] == ("release", "create"))
                upload = next(i for i, call in enumerate(calls) if call[1:3] == ("release", "upload"))
                publish = next(i for i, call in enumerate(calls) if call[1:3] == ("release", "edit"))
                self.assertLess(create, upload)
                self.assertLess(upload, publish)
                self.assertIn("--draft", calls[create])
                self.assertIn("--draft=false", calls[publish])
                self.assertIn("--latest=" + str("-" not in version).lower(), calls[publish])

    def test_public_releases_are_immutable_and_a_retargeted_tag_stays_unpublished(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            write_assets(folder, "1.2.3")
            calls = []
            def gh(*args, **kwargs):
                calls.append(args)
                return completed(stdout='{"isDraft": false}')
            with patch.object(release, "run", side_effect=gh), patch.object(release, "remote_sha", return_value=SHA):
                with self.assertRaises(release.ReleaseError):
                    release.publish("v1.2.3", SHA, folder, "hey-starling/starling")
            self.assertFalse(any(call[1:3] == ("release", "upload") for call in calls))
            calls.clear()
            with patch.object(release, "run", side_effect=lambda *args, **kwargs: calls.append(args) or completed(stdout='{"isDraft": true}')):
                with patch.object(release, "remote_sha", side_effect=[SHA, "2" * 40]), self.assertRaises(release.ReleaseError):
                    release.publish("v1.2.3", SHA, folder, "hey-starling/starling")
            self.assertTrue(any(call[1:3] == ("release", "upload") for call in calls))
            self.assertFalse(any(call[1:3] == ("release", "edit") for call in calls))


if __name__ == "__main__":
    unittest.main()
