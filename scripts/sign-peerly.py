#!/usr/bin/env python3
"""Sign and notarize a prebuilt Peerly app in Reason's macOS CI.

Required environment: PEERLY_MACOS_CSC_LINK, PEERLY_MACOS_P12_PASSWORD,
PEERLY_APPLE_TEAM_ID, plus either App Store Connect API credentials
(APPLE_API_KEY, APPLE_API_KEY_ID, APPLE_API_ISSUER) or Apple ID notarization
credentials (PEERLY_APPLE_ID, PEERLY_APPLE_PASSWORD). CSC_LINK accepts base64
or a local .p12/.pfx path/file URL; remote certificate downloads are
deliberately unsupported. The input app is read-only. No supplied executable or
script runs, and no tool output is printed. The five output files retain
Reason's existing signing metadata contract.
"""

import argparse
import base64
import hashlib
import importlib.util
import itertools
import json
import os
from pathlib import Path
import plistlib
import re
import secrets
import shlex
import shutil
import subprocess
import sys
import stat
import tempfile
from types import SimpleNamespace
from urllib.parse import unquote, urlparse
import uuid


APP_ID = "com.starling.app"
ENGINE_ID = APP_ID + ".engine"
TARGETS = {"aarch64-apple-darwin": "arm64", "x86_64-apple-darwin": "x86_64"}
SIGN_SECRET_NAMES = (
    "PEERLY_MACOS_CSC_LINK", "PEERLY_MACOS_P12_PASSWORD", "PEERLY_APPLE_TEAM_ID",
)
API_KEY_SECRET_NAMES = ("APPLE_API_KEY", "APPLE_API_KEY_ID", "APPLE_API_ISSUER")
APPLE_ID_SECRET_NAMES = ("PEERLY_APPLE_ID", "PEERLY_APPLE_PASSWORD")
SECRET_NAMES = SIGN_SECRET_NAMES + API_KEY_SECRET_NAMES + APPLE_ID_SECRET_NAMES
APP_FILES = {"Contents/Info.plist", "Contents/MacOS/Starling", "Contents/Resources/starling"}
# Optional, so apps built before Reason added it still sign; when present, Info.plist names it in CFBundleIconFile.
APP_ICON = "Contents/Resources/Starling.icns"
APP_DIRS = {"Contents", "Contents/MacOS", "Contents/Resources"}
PLIST_KEYS = {
    "CFBundleName", "CFBundleDisplayName", "CFBundleIdentifier", "CFBundleExecutable",
    "CFBundlePackageType", "CFBundleShortVersionString", "CFBundleVersion", "StarlingReleaseVersion",
    "LSMinimumSystemVersion", "LSMultipleInstancesProhibited", "NSHighResolutionCapable",
    "CFBundleURLTypes", "NSPrincipalClass", "NSLocalNetworkUsageDescription", "NSAppleEventsUsageDescription", "CFBundleIconFile",
}
PACKAGE_SPEC = importlib.util.spec_from_file_location("package_macos_app", Path(__file__).with_name("package-macos-app.py"))
PACKAGER = importlib.util.module_from_spec(PACKAGE_SPEC)
PACKAGE_SPEC.loader.exec_module(PACKAGER)


class ReleaseError(Exception):
    """A safe error message that does not contain credentials or tool output."""


def run(stage, argv):
    # security import has a password argument. Never print argv, captured output,
    # or CalledProcessError, including when a tool itself echoes credentials.
    child_env = {k: os.environ[k] for k in ("HOME", "TMPDIR", "USER", "LOGNAME", "LANG", "LC_ALL", "DEVELOPER_DIR")
                 if k in os.environ}
    child_env["PATH"] = "/usr/bin:/bin:/usr/sbin:/sbin"
    timeout = 1200 if argv[:3] == ["/usr/bin/xcrun", "notarytool", "submit"] else 180
    try:
        result = subprocess.run(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                text=True, env=child_env, check=False, timeout=timeout)
    except (OSError, subprocess.SubprocessError, UnicodeError):
        raise ReleaseError(f"{stage} could not run") from None
    if result.returncode:
        raise ReleaseError(f"{stage} failed (exit {result.returncode})")
    return result.stdout


def package_command(argv, *, check):
    # Reuse the existing DMG layout and resource while retaining the signer's
    # restricted subprocess environment, timeout, and safe error messages.
    commands = {"/usr/bin/lipo": "/usr/bin/lipo", "hdiutil": "/usr/bin/hdiutil", "osascript": "/usr/bin/osascript"}
    if not check or argv[0] not in commands:
        raise ReleaseError("unexpected DMG packaging command")
    return run("build DMG", [commands[argv[0]], *argv[1:]])


# Replace only this imported module's binding, not the shared subprocess module.
PACKAGER.subprocess = SimpleNamespace(run=package_command)


def certificate_bytes(value):
    value = value.strip()
    if "://" in value and not value.startswith("file:"):
        raise ReleaseError("remote certificate URLs are not supported")
    if value.startswith("file:"):
        parsed = urlparse(value)
        if parsed.netloc not in ("", "localhost") or parsed.query or parsed.fragment:
            raise ReleaseError("certificate file URL must be local")
        path = Path(unquote(parsed.path))
        if not path.is_absolute():
            raise ReleaseError("certificate file URL must be absolute")
    elif value.startswith(("/", "./", "../", "~")) or value.endswith((".p12", ".pfx")):
        path = Path(value).expanduser()
    else:
        if value.startswith("data:"):
            if not value.startswith("data:application/x-pkcs12;base64,"):
                raise ReleaseError("certificate data URL must contain PKCS#12 base64")
            value = value.split(",", 1)[1]
        try:
            data = base64.b64decode("".join(value.split()), validate=True)
        except ValueError:
            raise ReleaseError("PEERLY_MACOS_CSC_LINK must contain base64 or a local certificate file") from None
        if not data:
            raise ReleaseError("certificate data is empty")
        return data
    try:
        if path.is_symlink() or not path.is_file():
            raise ReleaseError("certificate must be a local regular file")
        data = path.read_bytes()
    except OSError:
        raise ReleaseError("certificate file could not be read") from None
    if not data:
        raise ReleaseError("certificate file is empty")
    return data


def credentials(env):
    for name in SIGN_SECRET_NAMES:
        if not env.get(name, "").strip():
            raise ReleaseError(f"missing required environment variable: {name}")
    team = env["PEERLY_APPLE_TEAM_ID"].strip()
    if not re.fullmatch(r"[A-Z0-9]{10}", team):
        raise ReleaseError("PEERLY_APPLE_TEAM_ID must contain 10 uppercase letters or digits")
    p12 = certificate_bytes(env["PEERLY_MACOS_CSC_LINK"])

    has_api_key = any(env.get(name, "").strip() for name in API_KEY_SECRET_NAMES)
    has_apple_id = any(env.get(name, "").strip() for name in APPLE_ID_SECRET_NAMES)
    if has_api_key:
        for name in API_KEY_SECRET_NAMES:
            if not env.get(name, "").strip():
                raise ReleaseError(f"missing required environment variable: {name}")
        key_id = env["APPLE_API_KEY_ID"].strip()
        if not re.fullmatch(r"[A-Z0-9]{10}", key_id):
            raise ReleaseError("APPLE_API_KEY_ID must contain 10 uppercase letters or digits")
        try:
            uuid.UUID(env["APPLE_API_ISSUER"].strip())
        except ValueError:
            raise ReleaseError("APPLE_API_ISSUER must be a UUID") from None
        pem = env["APPLE_API_KEY"].strip() + "\n"
        match = re.fullmatch(r"-{5}BEGIN[ ]PRIVATE KEY-{5}\s+([A-Za-z0-9+/=\s]+)"
                             r"-{5}END[ ]PRIVATE KEY-{5}\n", pem)
        try:
            der = base64.b64decode("".join(match[1].split()), validate=True) if match else b""
        except ValueError:
            der = b""
        if not der.startswith(b"\x30"):
            raise ReleaseError("APPLE_API_KEY must be raw PKCS#8 PEM")
        notary = ("api_key", pem, key_id, env["APPLE_API_ISSUER"].strip())
    elif has_apple_id:
        for name in APPLE_ID_SECRET_NAMES:
            if not env.get(name, "").strip():
                raise ReleaseError(f"missing required environment variable: {name}")
        apple_id = env["PEERLY_APPLE_ID"].strip()
        if "@" not in apple_id or any(ch.isspace() for ch in apple_id):
            raise ReleaseError("PEERLY_APPLE_ID must be an Apple ID email address")
        notary = ("apple_id", apple_id, env["PEERLY_APPLE_PASSWORD"].strip())
    else:
        raise ReleaseError("missing required notarization credentials: set APPLE_API_KEY/APPLE_API_KEY_ID/APPLE_API_ISSUER or PEERLY_APPLE_ID/PEERLY_APPLE_PASSWORD")
    return p12, notary, team


def write_private(path, data):
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as file:
        file.write(data)


def identity_for(output, team):
    identities = set()
    for line in output.splitlines():
        match = re.fullmatch(r'\s*\d+\) ([0-9A-Fa-f]{40}) "Developer ID Application: '
                             r'.+ \(([A-Z0-9]{10})\)"\s*', line)
        if match and match[2] == team:
            identities.add(match[1].upper())
    if len(identities) != 1:
        raise ReleaseError("expected exactly one valid Developer ID Application identity for the requested team")
    return identities.pop()


def requirement(identifier, team):
    return f'=anchor apple generic and certificate leaf[subject.OU] = "{team}" and identifier "{identifier}"'


def mac_versions(version):
    match = re.fullmatch(r"([1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-rc\.([1-9][0-9]*))?", version)
    if not match:
        raise ReleaseError("version must be X.Y.Z or X.Y.Z-rc.N without a leading v")
    major, minor, patch = map(int, match.group(1, 2, 3))
    candidate = int(match[4]) if match[4] else None
    if major > 9999 or minor > 99 or patch > 99 or (candidate and candidate > 255):
        raise ReleaseError("version exceeds macOS bundle version limits")
    short = f"{major}.{minor}.{patch}"
    return short, short + (f"fc{candidate}" if candidate else "")


def validate_app(value, version, target):
    short, build = mac_versions(version)
    if target not in TARGETS:
        raise ReleaseError("unsupported target")
    app = Path(value)
    if app.name != "Starling.app" or app.is_symlink() or not app.is_dir():
        raise ReleaseError("input must be a regular Starling.app directory")
    app = app.resolve()
    found = set()
    for path in itertools.chain((app,), app.rglob("*")):
        metadata = path.lstat()
        if metadata.st_mode & (stat.S_ISUID | stat.S_ISGID | stat.S_ISVTX):
            raise ReleaseError("app bundle contains unsafe file permissions")
        if path == app:
            continue
        relative = path.relative_to(app).as_posix()
        if stat.S_ISDIR(metadata.st_mode) and relative in APP_DIRS:
            continue
        if not stat.S_ISREG(metadata.st_mode) or relative not in APP_FILES | {APP_ICON} or metadata.st_nlink != 1:
            raise ReleaseError("app bundle contains an unexpected file, link, or plugin")
        found.add(relative)
    if not APP_FILES <= found:
        raise ReleaseError("app bundle is incomplete")
    icon = APP_ICON in found
    if icon:
        # An icns file starts with its own length; the size limit keeps a stray payload out of the bundle.
        size = (app / APP_ICON).stat().st_size
        with (app / APP_ICON).open("rb") as handle:
            header = handle.read(8)
        if size > 4 << 20 or header[:4] != b"icns" or int.from_bytes(header[4:], "big") != size:
            raise ReleaseError("app icon is not an icns image within the signing contract size limit")
    if (app / "Contents/Info.plist").stat().st_size > 65536:
        raise ReleaseError("app Info.plist exceeds the signing contract size limit")
    try:
        with (app / "Contents/Info.plist").open("rb") as handle:
            info = plistlib.load(handle)
    except (OSError, ValueError):
        raise ReleaseError("app Info.plist could not be read") from None
    expected = {
        "CFBundleName": "Starling", "CFBundleDisplayName": "Starling", "CFBundleIdentifier": APP_ID,
        "CFBundleExecutable": "Starling", "CFBundlePackageType": "APPL", "CFBundleShortVersionString": short,
        "CFBundleVersion": build, "StarlingReleaseVersion": version, "LSMinimumSystemVersion": "12.0",
        "NSPrincipalClass": "NSApplication",
    }
    if not isinstance(info, dict) or set(info) - PLIST_KEYS or any(info.get(k) != v for k, v in expected.items()):
        raise ReleaseError("app identity, version, or Info.plist keys do not match the signing contract")
    if info.get("CFBundleIconFile") != ("Starling" if icon else None):
        raise ReleaseError("app icon and CFBundleIconFile do not match the signing contract")
    if "CFBundleURLTypes" in info and info["CFBundleURLTypes"] != PACKAGER.info_plist(version)["CFBundleURLTypes"]:
        raise ReleaseError("app URL handlers do not match the message-only signing contract")
    for name in ("NSLocalNetworkUsageDescription", "NSAppleEventsUsageDescription"):
        if not isinstance(info.get(name), str) or not info[name].strip():
            raise ReleaseError("app is missing a required permission usage description")
    for relative in ("Contents/MacOS/Starling", "Contents/Resources/starling"):
        executable = app / relative
        if not executable.stat().st_mode & 0o111:
            raise ReleaseError("app executable is missing its execute permission")
        run("verify app architecture", ["/usr/bin/lipo", str(executable), "-verify_arch", TARGETS[target]])
    return app


def release(args, env):
    if env.get("CI", "").lower() not in ("true", "1") or sys.platform != "darwin":
        raise ReleaseError("formal app signing requires macOS CI")
    original_app = validate_app(args.app, args.version, args.target)
    output = Path(args.output).resolve()
    if output == original_app or original_app in output.parents:
        raise ReleaseError("output must not be inside the input app")
    name = f"Starling-{args.version}-{args.target}.dmg"
    zip_name = f"Starling-{args.version}-{args.target}.zip"
    destinations = [output / name, output / (name + ".sha256"), output / (name + ".signing.json"),
                    output / zip_name, output / (zip_name + ".sha256")]
    if any(path.exists() or path.is_symlink() for path in destinations):
        raise ReleaseError("release output already exists; use an empty output directory")
    p12_data, notary, team = credentials(env)

    with tempfile.TemporaryDirectory(prefix="peerly-sign-") as directory:
        temporary = Path(directory)
        temporary.chmod(0o700)
        p12 = temporary / "identity.p12"
        key = temporary / f"AuthKey_{notary[2]}.p8" if notary[0] == "api_key" else None
        keychain = temporary / "signing.keychain-db"
        staging = temporary / "dist"
        staging.mkdir()
        app = staging / "Starling.app"
        shutil.copytree(original_app, app, symlinks=True)
        validate_app(app, args.version, args.target)
        entitlements = temporary / "entitlements.plist"
        entitlements.write_bytes(plistlib.dumps({"com.apple.security.automation.apple-events": True}))
        write_private(p12, p12_data)
        if notary[0] == "api_key":
            write_private(key, notary[1].encode())
        password = secrets.token_urlsafe(32)
        # The full certificate chain is resolved through the search list even
        # with codesign --keychain. Save it before create-keychain can change it.
        try:
            original = shlex.split(run("read keychain search list", ["/usr/bin/security", "list-keychains", "-d", "user"]))
        except ValueError:
            raise ReleaseError("could not parse keychain search list") from None
        try:
            run("create temporary keychain", ["/usr/bin/security", "create-keychain", "-p", password, str(keychain)])
            run("unlock temporary keychain", ["/usr/bin/security", "unlock-keychain", "-p", password, str(keychain)])
            run("configure temporary keychain", ["/usr/bin/security", "set-keychain-settings", "-lut", "3600", str(keychain)])
            run("set temporary keychain search list", ["/usr/bin/security", "list-keychains", "-d", "user", "-s", str(keychain), *original])
            run("import Developer ID certificate", ["/usr/bin/security", "import", str(p12), "-k", str(keychain),
                                                    "-P", env["PEERLY_MACOS_P12_PASSWORD"], "-T", "/usr/bin/codesign"])
            run("authorize codesign", ["/usr/bin/security", "set-key-partition-list", "-S", "apple-tool:,apple:,codesign:",
                                       "-s", "-k", password, str(keychain)])
            identity = identity_for(run("find Developer ID identity", ["/usr/bin/security", "find-identity", "-v", "-p", "codesigning", str(keychain)]), team)
            engine = app / "Contents/Resources/starling"
            sign = ["/usr/bin/codesign", "--force", "--sign", identity, "--keychain", str(keychain)]
            for label, path, identifier in (("engine", engine, ENGINE_ID), ("app", app, APP_ID)):
                run(f"sign {label}", [*sign, "--options", "runtime", "--timestamp", "--identifier", identifier,
                                      "--entitlements", str(entitlements), str(path)])
                run(f"verify {label}", ["/usr/bin/codesign", "--verify", "--deep", "--strict", "-R",
                                        requirement(identifier, team), str(path)])
            run("verify launcher", ["/usr/bin/codesign", "--verify", "--strict", "-R", requirement(APP_ID, team),
                                    str(app / "Contents/MacOS/Starling")])
            try:
                dmg = PACKAGER.build_dmg(app, args.target, args.version, staging)
            except (OSError, ValueError):
                raise ReleaseError("build DMG failed") from None
            if not dmg.is_file():
                raise ReleaseError("hdiutil did not produce the DMG")
            run("sign DMG", [*sign, "--timestamp", "--identifier", APP_ID + ".dmg", str(dmg)])
            run("verify DMG", ["/usr/bin/codesign", "--verify", "--strict", "-R", requirement(APP_ID + ".dmg", team), str(dmg)])
            if notary[0] == "api_key":
                notary_args = ["--key", str(key), "--key-id", notary[2], "--issuer", notary[3]]
            else:
                notary_args = ["--apple-id", notary[1], "--team-id", team, "--password", notary[2]]
            reply = run("submit notarization", ["/usr/bin/xcrun", "notarytool", "submit", str(dmg), *notary_args,
                        "--wait", "--output-format", "json"])
            try:
                notarization = json.loads(reply)
            except (ValueError, TypeError):
                raise ReleaseError("notarization returned invalid JSON") from None
            if not isinstance(notarization, dict) or notarization.get("status") != "Accepted":
                raise ReleaseError("notarization was not Accepted")
            submission_id = notarization.get("id")
            try:
                uuid.UUID(submission_id)
            except (ValueError, TypeError, AttributeError):
                raise ReleaseError("notarization returned an invalid submission ID") from None
            run("staple notarization ticket", ["/usr/bin/xcrun", "stapler", "staple", str(dmg)])
            run("validate notarization ticket", ["/usr/bin/xcrun", "stapler", "validate", str(dmg)])
            # The DMG's submission notarized the app inside it too: its own ticket goes with the zipped copy, so an
            # update can check it offline.
            run("staple app notarization ticket", ["/usr/bin/xcrun", "stapler", "staple", str(app)])
            run("validate app notarization ticket", ["/usr/bin/xcrun", "stapler", "validate", str(app)])
            run("assess app with Gatekeeper", ["/usr/sbin/spctl", "--assess", "--type", "execute", "--verbose=2", str(app)])
            run("assess DMG with Gatekeeper", ["/usr/sbin/spctl", "--assess", "--type", "open", "--context", "context:primary-signature", "--verbose=2", str(dmg)])
            update = staging / zip_name
            run("zip app for updates", ["/usr/bin/ditto", "-c", "-k", "--keepParent", str(app), str(update)])
            if not update.is_file():
                raise ReleaseError("ditto did not produce the update zip")
        finally:
            # Always attempt both operations, even if restoring the search list fails.
            cleanup_failed = False
            for label, command in (
                ("restore keychain search list", ["/usr/bin/security", "list-keychains", "-d", "user", "-s", *original]),
                ("delete temporary keychain", ["/usr/bin/security", "delete-keychain", str(keychain)]),
            ):
                try:
                    run(label, command)
                except ReleaseError:
                    cleanup_failed = True
            if cleanup_failed:
                raise ReleaseError("temporary signing keychain cleanup failed") from None

        # No release artifact is exposed before every signing, Apple and cleanup
        # step succeeds. Hash the stapled DMG, never its pre-notarization contents.
        digest = hashlib.sha256(dmg.read_bytes()).hexdigest()
        checksum = staging / (name + ".sha256")
        checksum.write_text(f"{digest}  {name}\n")
        zip_digest = hashlib.sha256(update.read_bytes()).hexdigest()
        zip_checksum = staging / (zip_name + ".sha256")
        zip_checksum.write_text(f"{zip_digest}  {zip_name}\n")
        metadata = staging / (name + ".signing.json")
        metadata.write_text(json.dumps({"product": "Starling", "version": args.version, "target": args.target,
                                       "bundle_id": APP_ID, "engine_id": ENGINE_ID, "team_id": team,
                                       "notarization_id": submission_id, "sha256": digest,
                                       "zip_sha256": zip_digest}, indent=2) + "\n")
        output.mkdir(parents=True, exist_ok=True)
        for source, destination in zip((dmg, checksum, metadata, update, zip_checksum), destinations):
            # A sibling temporary file also handles different source/output volumes.
            pending = destination.with_name(destination.name + ".partial")
            try:
                shutil.copyfile(source, pending)
                os.replace(pending, destination)
            finally:
                pending.unlink(missing_ok=True)
    return destinations[0]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", required=True)
    parser.add_argument("--target", required=True, choices=TARGETS)
    parser.add_argument("--version", required=True)
    parser.add_argument("--output", required=True)
    args = parser.parse_args(argv)
    try:
        path = release(args, os.environ)
    except ReleaseError as error:
        print(f"peerly-sign: {error}", file=sys.stderr)
        return 1
    except Exception as error:
        # Do not let an unexpected subprocess exception expose its secret argv.
        print(f"peerly-sign: internal failure ({type(error).__name__})", file=sys.stderr)
        return 1
    print(path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
