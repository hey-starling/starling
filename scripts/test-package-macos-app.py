#!/usr/bin/env python3
"""Isolated stdlib self-check; mocks lipo/Swift/hdiutil and never runs an app or daemon."""

import contextlib
import hashlib
import importlib.util
import io
import plistlib
import tempfile
from pathlib import Path
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("package_macos_app", Path(__file__).with_name("package-macos-app.py"))
package = importlib.util.module_from_spec(spec)
spec.loader.exec_module(package)


def snapshot(folder):
    return {str(path.relative_to(folder)): (path.lstat().st_mode, path.readlink().as_posix() if path.is_symlink()
            else hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None)
            for path in folder.rglob("*")}


def check():
    calls = []

    def command(arguments, *, check):
        assert check
        calls.append(arguments)
        if arguments[0] == "/usr/bin/lipo":
            assert arguments[2:] == ["-verify_arch", arch]
            assert len(arguments) == 4 and Path(arguments[1]).is_file()
        elif arguments[0] == "swiftc":
            Path(arguments[arguments.index("-o") + 1]).write_bytes(b"mock swift executable")
        elif arguments[:2] == ["hdiutil", "create"]:
            staging = Path(arguments[arguments.index("-srcfolder") + 1])
            assert arguments[arguments.index("-format") + 1] == "UDRW"
            assert sorted(path.name for path in staging.iterdir()) == [".background", "Applications", "Starling.app"]
            assert (staging / "Applications").readlink() == Path("/Applications")
            assert (staging / "Starling.app/Contents/Resources/starling").read_bytes() == b"read-only engine"
            assert (staging / ".background/background.tiff").read_bytes() == package.BACKGROUND.read_bytes()
            Path(arguments[-1]).write_bytes(b"mock writable image")
        elif arguments[:2] == ["hdiutil", "attach"]:
            assert Path(arguments[2]).read_bytes() == b"mock writable image" and "-readwrite" in arguments
            Path(arguments[arguments.index("-mountpoint") + 1]).mkdir()
        elif arguments[0] == "osascript":
            # Finder lays out the mounted volume and records it there.
            assert arguments[1:3] == ["-e", package.LAYOUT] and len(arguments) == 4
            (Path(arguments[3]) / ".DS_Store").write_bytes(b"mock window layout")
        elif arguments[:2] == ["hdiutil", "detach"]:
            assert (Path(arguments[2]) / ".DS_Store").is_file()
        elif arguments[:2] == ["hdiutil", "convert"]:
            assert Path(arguments[2]).read_bytes() == b"mock writable image"
            assert arguments[arguments.index("-format") + 1] == "UDZO"
            Path(arguments[arguments.index("-o") + 1]).write_bytes(b"mock disk image")
        else:
            raise AssertionError(f"unexpected command: {arguments}")

    with tempfile.TemporaryDirectory(prefix="peerly-package-test-") as temporary:
        root = Path(temporary)
        binary = root / "input with spaces" / "reason-network"
        binary.parent.mkdir()
        binary.write_bytes(b"read-only engine")
        binary.chmod(0o444)
        before = snapshot(binary.parent)
        for target, arch in package.TARGETS.items():
            output = root / f"artifacts with spaces {arch}"
            argv = ["--binary", str(binary), "--target", target, "--version", "1.2.3-rc.4", "--output", str(output)]
            with patch.object(package.subprocess, "run", command), contextlib.redirect_stdout(io.StringIO()):
                assert package.main(argv + ["--app-only"]) == 0
                app = output / "Starling.app"
                info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
                assert info["CFBundleName"] == "Starling"
                assert info["CFBundleIdentifier"] == "com.starling.app"
                assert info["CFBundleVersion"] == "1.2.3fc4"
                assert info["CFBundleShortVersionString"] == "1.2.3"
                assert info["StarlingReleaseVersion"] == "1.2.3-rc.4"
                assert info["LSMinimumSystemVersion"] == "12.0" and info["NSLocalNetworkUsageDescription"]
                assert info["NSAppleEventsUsageDescription"]
                assert info["CFBundleIconFile"] == "Starling"
                assert info["CFBundleURLTypes"] == [{"CFBundleURLName": "com.starling.app.messages", "CFBundleURLSchemes": ["starling"], "CFBundleTypeRole": "Viewer"}]
                assert (app / "Contents/Resources/Starling.icns").read_bytes() == package.ICON.read_bytes()
                assert calls[-2] == ["/usr/bin/lipo", str(binary.resolve()), "-verify_arch", arch]
                assert f"{arch}-apple-macosx12.0" in calls[-1]
                assert Path(calls[-1][calls[-1].index("-module-cache-path") + 1]).is_relative_to(output.resolve())
                assert not any(output.glob("*.dmg"))
                app_before = snapshot(app)
                start = len(calls)
                assert package.main(["--dmg-from-app", str(app), "--target", target, "--version", "1.2.3-rc.4", "--output", str(output)]) == 0
                assert calls[start] == ["/usr/bin/lipo", str(app.resolve() / "Contents/MacOS/Starling"), "-verify_arch", arch]
                assert calls[start + 1] == ["/usr/bin/lipo", str(app.resolve() / "Contents/Resources/starling"), "-verify_arch", arch]
                assert [call[:2] for call in calls[start + 2:]] == [
                    ["hdiutil", "create"], ["hdiutil", "attach"], ["osascript", "-e"], ["hdiutil", "detach"], ["hdiutil", "convert"]]
                assert snapshot(app) == app_before
                assert (output / f"Starling-1.2.3-rc.4-{target}.dmg").read_bytes() == b"mock disk image"
                assert sorted(path.name for path in output.iterdir()) == ["Starling-1.2.3-rc.4-" + target + ".dmg", "Starling.app"]
                with contextlib.redirect_stderr(io.StringIO()):
                    assert package.main(argv + ["--app-only"]) == 1  # signed/existing output stays intact
                assert snapshot(app) == app_before
        assert snapshot(binary.parent) == before
        assert sorted(path.name for path in root.iterdir()) == ["artifacts with spaces arm64", "artifacts with spaces x86_64", "input with spaces"]
        assert all(call[0] in {"/usr/bin/lipo", "swiftc", "hdiutil", "osascript"} for call in calls)
    assert package.mac_versions("1.2.3") == ("1.2.3", "1.2.3")
    for version in ("../1.2.3", "v1.2.3", "1.2.3-rc.0", "1.2.3-rc.256", "1.2.3-beta.1"):
        try:
            package.mac_versions(version)
        except ValueError:
            pass
        else:
            raise AssertionError(f"invalid version accepted: {version}")
    source = package.SOURCE.read_text()
    # The engine inside is the one on the Mac and updates the whole app: Peerly hands it the command line and the
    # login service (`reason-network peerly`), shows the island while open, and leaves updates on.
    assert 'REASON_NETWORK_NO_UPDATE' not in source
    assert 'launchctl' not in source
    assert 'process.arguments = ["peerly"]' in source
    assert 'process.arguments = ["tray"]' in source
    assert 'Library/Application Support/Peerly' in source
    assert 'Bundle.main.bundleURL.deletingLastPathComponent()' not in source
    assert 'process.standardOutput = FileHandle.nullDevice' in source
    assert 'process.standardError = FileHandle.nullDevice' in source
    print("PASS: both architectures, rc/release versions, spaced paths, read-only inputs, app-only/signed-app DMG, no credentials or launch, private runtime paths, one engine with updates on")


if __name__ == "__main__":
    check()
