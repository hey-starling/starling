#!/usr/bin/env python3
"""Build Peerly without launching it or accessing signing credentials.

Build: --binary PATH --target TARGET --version X.Y.Z[-rc.N] --output DIR [--app-only]
After CI signs/staples the app: --dmg-from-app PATH --target TARGET --version VERSION --output DIR
Existing output artifacts are never overwritten. The supplied binary and signed app are read-only inputs.
The DMG window (background, icon size and places) is laid out by Finder, so --dmg-from-app needs a logged-in Mac.
"""

import argparse
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path


TARGETS = {"aarch64-apple-darwin": "arm64", "x86_64-apple-darwin": "x86_64"}
BUNDLE_ID = "com.starling.app"
SOURCE = Path(__file__).resolve().parents[1] / "desktop" / "macos" / "Peerly.swift"
# Rendered from desktop/macos/art/*.svg: the Dock icon, and the DMG window's 660x420 background (@1x and @2x).
ICON = SOURCE.with_name("Peerly.icns")
BACKGROUND = SOURCE.with_name("dmg-background.tiff")
# The icons sit at the two ends of the background's arrow. The window's bounds take the title bar too (28 points).
LAYOUT = """
on run argv
    tell application "Finder"
        set theDisk to disk of item (POSIX file (item 1 of argv) as alias)
        open theDisk
        set theWindow to container window of theDisk
        set current view of theWindow to icon view
        set toolbar visible of theWindow to false
        set statusbar visible of theWindow to false
        set bounds of theWindow to {200, 120, 860, 568}
        set theOptions to icon view options of theWindow
        set arrangement of theOptions to not arranged
        set icon size of theOptions to 104
        set text size of theOptions to 12
        set background picture of theOptions to file ".background:background.tiff" of theDisk
        set position of item "Starling.app" of theDisk to {115, 204}
        set position of item "Applications" of theDisk to {545, 204}
        update theDisk without registering applications
        delay 1
        close theWindow
    end tell
end run
"""


def mac_versions(version):
    match = re.fullmatch(r"([1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-rc\.([1-9][0-9]*))?", version)
    if not match:
        raise ValueError("version must be X.Y.Z or X.Y.Z-rc.N")
    major, minor, patch = map(int, match.group(1, 2, 3))
    if major > 9999 or minor > 99 or patch > 99:
        raise ValueError("macOS bundle version requires major <= 9999 and minor/patch <= 99")
    short = f"{major}.{minor}.{patch}"
    candidate = match.group(4)
    if candidate and int(candidate) > 255:
        raise ValueError("macOS release candidate number must be 1..255")
    return short, short + (f"fc{int(candidate)}" if candidate else "")


def info_plist(version):
    short, build = mac_versions(version)
    return {
        "CFBundleName": "Starling",
        "CFBundleDisplayName": "Starling",
        "CFBundleIdentifier": BUNDLE_ID,
        "CFBundleExecutable": "Starling",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": short,
        "CFBundleVersion": build,
        "StarlingReleaseVersion": version,
        "LSMinimumSystemVersion": "12.0",
        "LSMultipleInstancesProhibited": True,
        "NSHighResolutionCapable": True,
        "NSPrincipalClass": "NSApplication",
        "CFBundleIconFile": "Starling",
        "CFBundleURLTypes": [{"CFBundleURLName": BUNDLE_ID + ".messages", "CFBundleURLSchemes": ["starling"], "CFBundleTypeRole": "Viewer"}],
        "NSLocalNetworkUsageDescription": "Starling connects coding agent sessions with teammates on your local network.",
        "NSAppleEventsUsageDescription": "Starling locates the existing Terminal or iTerm session when you open a conversation.",
    }


def verify_arch(binary, target):
    if not binary.is_file():
        raise ValueError(f"missing executable: {binary}")
    subprocess.run(["/usr/bin/lipo", str(binary), "-verify_arch", TARGETS[target]], check=True)


def build_app(binary, target, version, output):
    binary = binary.resolve(strict=True)
    if not binary.is_file():
        raise ValueError("--binary must name a file")
    destination = output / "Starling.app"
    if destination.exists() or destination.is_symlink():
        raise ValueError(f"output already exists: {destination}")
    verify_arch(binary, target)
    with tempfile.TemporaryDirectory(prefix=".starling-app-", dir=output) as temporary:
        app = Path(temporary) / "Starling.app"
        contents = app / "Contents"
        executable = contents / "MacOS" / "Starling"
        resources = contents / "Resources"
        executable.parent.mkdir(parents=True)
        resources.mkdir()
        with (contents / "Info.plist").open("wb") as handle:
            plistlib.dump(info_plist(version), handle, sort_keys=True)
        shutil.copy2(binary, resources / "starling")
        (resources / "starling").chmod(0o755)
        shutil.copy2(ICON, resources / "Starling.icns")
        subprocess.run([
            "swiftc", "-O", "-target", f"{TARGETS[target]}-apple-macosx12.0",
            "-module-cache-path", str(Path(temporary) / "module-cache"),
            "-framework", "AppKit", "-framework", "UserNotifications", "-framework", "WebKit", str(SOURCE), str(SOURCE.with_name("MessageLinks.swift")), "-o", str(executable),
        ], check=True)
        app.rename(destination)
    return destination


def build_dmg(app, target, version, output):
    app = app.resolve(strict=True)
    expected = info_plist(version)
    with (app / "Contents" / "Info.plist").open("rb") as handle:
        actual = plistlib.load(handle)
    for key in ("CFBundleIdentifier", "CFBundleExecutable", "CFBundleShortVersionString", "CFBundleVersion"):
        if actual.get(key) != expected[key]:
            raise ValueError(f"input app has unexpected {key}")
    verify_arch(app / "Contents" / "MacOS" / "Starling", target)
    verify_arch(app / "Contents" / "Resources" / "starling", target)
    destination = output / f"Starling-{version}-{target}.dmg"
    if destination.exists() or destination.is_symlink():
        raise ValueError(f"output already exists: {destination}")
    with tempfile.TemporaryDirectory(prefix=".starling-dmg-", dir=output) as temporary:
        temporary = Path(temporary)
        staging = temporary / "contents"
        staging.mkdir()
        shutil.copytree(app, staging / "Starling.app", symlinks=True)
        (staging / "Applications").symlink_to("/Applications", target_is_directory=True)
        (staging / ".background").mkdir()
        shutil.copy2(BACKGROUND, staging / ".background" / "background.tiff")
        # Laid out on a writable copy, then compressed: Finder can only record the window on a volume it can write.
        writable, mount = temporary / "writable.dmg", temporary / "mount"
        subprocess.run([
            "hdiutil", "create", "-volname", "Starling", "-srcfolder", str(staging),
            "-format", "UDRW", "-fs", "HFS+", str(writable),
        ], check=True)
        subprocess.run([
            "hdiutil", "attach", str(writable), "-readwrite", "-noverify", "-noautoopen",
            "-mountpoint", str(mount), "-quiet",
        ], check=True)
        try:
            lay_out(mount)
        finally:
            subprocess.run(["hdiutil", "detach", str(mount), "-quiet"], check=True)
        image = temporary / destination.name
        subprocess.run(["hdiutil", "convert", str(writable), "-format", "UDZO", "-o", str(image), "-quiet"], check=True)
        image.rename(destination)
    return destination


def lay_out(volume):
    """Has Finder record the DMG window in the volume's .DS_Store, which it writes a moment after."""
    subprocess.run(["osascript", "-e", LAYOUT, str(volume)], check=True)
    deadline = time.monotonic() + 10
    while not (volume / ".DS_Store").is_file():
        if time.monotonic() > deadline:
            raise ValueError("Finder did not record the DMG window")
        time.sleep(0.2)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, help="compiled reason-network engine; not used with --dmg-from-app")
    parser.add_argument("--target", choices=TARGETS, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--app-only", action="store_true", help="build the unsigned app for CI signing")
    parser.add_argument("--dmg-from-app", type=Path, help="package this already signed/stapled app without changing it")
    args = parser.parse_args(argv)
    if args.dmg_from_app and args.app_only:
        parser.error("--dmg-from-app and --app-only cannot be combined")
    if not args.dmg_from_app and not args.binary:
        parser.error("--binary is required to build the app")
    try:
        mac_versions(args.version)
        output = args.output.resolve()
        output.mkdir(parents=True, exist_ok=True)
        app = args.dmg_from_app or build_app(args.binary, args.target, args.version, output)
        artifact = app if args.app_only else build_dmg(app, args.target, args.version, output)
        print(artifact)
        return 0
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"package-macos-app: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
