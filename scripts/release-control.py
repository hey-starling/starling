#!/usr/bin/env python3
"""Validate release tags and publish complete, verified release assets."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
import uuid
import zipfile


class ReleaseError(Exception):
    pass


def run(*args, allow_failure=False):
    result = subprocess.run(args, capture_output=True, text=True)
    if result.returncode and not allow_failure:
        raise ReleaseError(f"{args[0]} {args[1]} failed (exit {result.returncode})")
    return result


def release_version(tag):
    if not re.fullmatch(r"v\d+\.\d+\.\d+(?:-rc\.\d+)?", tag):
        raise ReleaseError("tag must be vMAJOR.MINOR.PATCH or vMAJOR.MINOR.PATCH-rc.N")
    return tag[1:]


def validate(tag, publish=False):
    if attempt := os.environ.get("GITHUB_RUN_ATTEMPT"):
        if attempt != "1":
            raise ReleaseError("dispatch a new workflow run instead of rerunning jobs; signing inputs are immutable")
    if os.environ.get("GITHUB_EVENT_NAME") == "workflow_dispatch" and os.environ.get("GITHUB_REF") != "refs/heads/main":
        raise ReleaseError("manual releases must run the workflow from main")
    if tag:
        version = release_version(tag)
        sha = run("git", "rev-parse", "--verify", f"refs/tags/{tag}^{{commit}}").stdout.strip()
    else:
        if publish or os.environ.get("GITHUB_EVENT_NAME") != "workflow_dispatch" or os.environ.get("GITHUB_REF") != "refs/heads/main":
            raise ReleaseError("a tag is required for publication; snapshots require a manual main run")
        sha = os.environ.get("GITHUB_SHA", "")
        if not re.fullmatch(r"[0-9a-f]{40}", sha):
            raise ReleaseError("snapshot requires an immutable workflow commit")
        version = None
    if run("git", "merge-base", "--is-ancestor", sha, "refs/remotes/origin/main", allow_failure=True).returncode:
        raise ReleaseError("the release tag must point to a commit already on main")
    cargo = tomllib.loads(run("git", "show", f"{sha}:Cargo.toml").stdout)
    lock = tomllib.loads(run("git", "show", f"{sha}:Cargo.lock").stdout)
    if version is None:
        version = cargo["package"]["version"]
        release_version("v" + version)
    locked = [p["version"] for p in lock["package"] if p["name"] == cargo["package"]["name"]]
    if cargo["package"]["version"] != version or locked != [version]:
        raise ReleaseError("tag, Cargo.toml and Cargo.lock package versions must match")
    values = {"tag": tag, "version": version, "sha": sha, "prerelease": str("-" in version).lower(),
              "publish": str(publish).lower()}
    if output := os.environ.get("GITHUB_OUTPUT"):
        with open(output, "a", encoding="utf-8") as stream:
            for key, value in values.items():
                stream.write(f"{key}={value}\n")
    return values


def source_plan(values, destination):
    """Bind unsigned apps to this workflow's immutable source, run and attempt."""
    repository = os.environ.get("GITHUB_REPOSITORY")
    workflow_sha = os.environ.get("GITHUB_SHA", "")
    if repository != "hey-starling/starling" or not re.fullmatch(r"[0-9a-f]{40}", workflow_sha):
        raise ReleaseError("source plan requires the trusted Reason workflow")
    run_id, attempt = (int(os.environ.get(name, "0")) for name in ("GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT"))
    if run_id <= 0 or attempt <= 0:
        raise ReleaseError("source plan requires a workflow run and attempt")
    source = {"repository": repository, "workflow": ".github/workflows/release.yml",
              "run_id": run_id, "run_attempt": attempt, "workflow_sha": workflow_sha,
              "source_sha": values["sha"], "tag": values["tag"], "version": values["version"]}
    destination.write_text(json.dumps(source, indent=2) + "\n")
    return source


def prepare_app(app, source_file, target, output):
    if target not in MACOS or app.name != "Starling.app" or not app.is_dir() or app.is_symlink():
        raise ReleaseError("expected a Starling app and a supported macOS target")
    source = json.loads(source_file.read_text())
    output.mkdir(parents=True, exist_ok=False)
    archive = output / "Starling.app.zip"
    # zipfile preserves executable modes without adding ditto's __MACOSX resource forks.
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
        for path in sorted(app.rglob("*")):
            if path.is_symlink() or not (path.is_file() or path.is_dir()):
                raise ReleaseError("unsigned app contains an unsupported file")
            if path.is_file():
                bundle.write(path, path.relative_to(app.parent))
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    (output / "source.json").write_text(json.dumps({"source": source, "target": target,
                                                  "app_sha256": digest}, indent=2) + "\n")


def unpack_app(folder, source_file, target, version, sha, output):
    """Verify a same-run artifact before extracting it without Apple credentials."""
    archive, manifest_file = folder / "Starling.app.zip", folder / "source.json"
    for path, limit in ((archive, 1 << 30), (manifest_file, 1 << 20), (source_file, 1 << 20)):
        if path.is_symlink() or not path.is_file() or not 0 < path.stat().st_size <= limit:
            raise ReleaseError("invalid unsigned app input or size")
    source = json.loads(source_file.read_text())
    expected = {"repository": "hey-starling/starling", "workflow": ".github/workflows/release.yml",
                "run_id": int(os.environ.get("GITHUB_RUN_ID", "0")), "run_attempt": 1,
                "workflow_sha": os.environ.get("GITHUB_SHA"), "source_sha": sha, "version": version}
    if (not isinstance(source, dict) or set(source) != {*expected, "tag"}
            or any(source.get(key) != value for key, value in expected.items())
            or source["tag"] not in ("", "v" + version)
            or expected["run_id"] <= 0 or os.environ.get("GITHUB_RUN_ATTEMPT") != "1"
            or os.environ.get("GITHUB_REPOSITORY") != expected["repository"]
            or not re.fullmatch(r"[0-9a-f]{40}", sha)
            or not re.fullmatch(r"[0-9a-f]{40}", expected["workflow_sha"] or "")):
        raise ReleaseError("unsigned app source does not match this validated run")
    manifest = json.loads(manifest_file.read_text())
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if manifest != {"source": source, "target": target, "app_sha256": digest} or target not in MACOS:
        raise ReleaseError("unsigned app source, target or checksum mismatch")
    if output.exists() or output.is_symlink():
        raise ReleaseError("unsigned app output already exists")
    # Peerly's signing contract permits only these files and directories. An
    # allowlist also rejects traversal, case aliases, links and embedded plugins.
    files = {"Starling.app/Contents/" + name for name in
             ("Info.plist", "MacOS/Starling", "Resources/starling", "Resources/Starling.icns")}
    directories = {"Starling.app/", "Starling.app/Contents/", "Starling.app/Contents/MacOS/", "Starling.app/Contents/Resources/"}
    try:
        with zipfile.ZipFile(archive) as bundle:
            entries = bundle.infolist()
            if (not 0 < len(entries) <= len(files | directories)
                    or sum(item.file_size for item in entries) > 2 << 30):
                raise ReleaseError("unsigned app archive expands beyond its limit")
            seen = set()
            for item in entries:
                mode = item.external_attr >> 16
                allowed = directories if item.is_dir() else files
                kind = stat.S_IFDIR if item.is_dir() else stat.S_IFREG
                if (item.filename not in allowed or item.filename in seen
                        or item.orig_filename != item.filename or item.flag_bits & 1
                        or stat.S_IFMT(mode) not in (0, kind) or mode & 0o7000
                        or item.file_size > 768 << 20):
                    raise ReleaseError("unsafe unsigned app archive entry")
                seen.add(item.filename)
            if not files - {"Starling.app/Contents/Resources/Starling.icns"} <= seen:
                raise ReleaseError("unsigned app archive is incomplete")
            with tempfile.TemporaryDirectory(prefix=".peerly-input-", dir=output.parent) as temporary:
                staging = Path(temporary) / "input"
                staging.mkdir()
                for item in entries:
                    destination = staging / item.filename
                    if item.is_dir():
                        destination.mkdir(parents=True, exist_ok=True)
                    else:
                        destination.parent.mkdir(parents=True, exist_ok=True)
                        with bundle.open(item) as incoming, destination.open("xb") as outgoing:
                            shutil.copyfileobj(incoming, outgoing)
                        destination.chmod(0o755 if item.external_attr >> 16 & 0o111 else 0o644)
                staging.rename(output)
    except zipfile.BadZipFile:
        raise ReleaseError("invalid unsigned app zip") from None


MACOS = ("aarch64-apple-darwin", "x86_64-apple-darwin")
LINUX = ("x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl")
WINDOWS = ("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")
# Public leaf fingerprint from the existing v1.0.16 installer; Peerly has a separate identity.
CLI_SIGNING_CERT = "2a3f04d234083a91d711dd315cd12057fbeede57"


def check_installer_pin(installer, expected=None):
    pins = re.findall(r'^release_cert="([^"]*)"$', installer.read_text(), re.MULTILINE)
    allowed = ([CLI_SIGNING_CERT], [""]) if expected is None else ([expected],)
    if pins not in allowed:
        raise ReleaseError("the CLI installer must retain its existing signing-certificate pin or stay unpinned for Developer ID signing")


def pin_installer(installer, signing):
    certificates = []
    teams = []
    for target in MACOS:
        cert, team, status = (signing / (target + suffix) for suffix in (".cert", ".team", ".status"))
        if not status.is_file() or status.read_text().strip() != "signed":
            raise ReleaseError(f"missing macOS CLI signing status: {target}")
        has_cert, has_team = cert.is_file(), team.is_file()
        if has_cert == has_team:
            raise ReleaseError(f"missing or ambiguous macOS CLI signing evidence: {target}")
        if has_cert:
            if cert.read_text().strip().lower() != CLI_SIGNING_CERT:
                raise ReleaseError(f"legacy CLI signing identity changed: {target}")
            certificates.append(str(cert))
        else:
            team_id = team.read_text().strip()
            if not re.fullmatch(r"[A-Z0-9]{10}", team_id):
                raise ReleaseError(f"invalid CLI developer team: {target}")
            teams.append(team_id)
    if certificates and teams:
        raise ReleaseError("macOS CLI builds must use the same signing mode")
    if teams:
        if len(set(teams)) != 1:
            raise ReleaseError("macOS CLI builds must use the same developer team")
        check_installer_pin(installer, expected="")
        return "team"
    run("sh", str(Path(__file__).with_name("pin-signing-cert.sh")), str(installer), *certificates)
    check_installer_pin(installer, expected=CLI_SIGNING_CERT)
    return "cert"


def assets_for(version):
    archives = [f"starling-{target}.tar.gz" for target in (*MACOS, *LINUX)]
    archives += [f"starling-{target}.zip" for target in WINDOWS]
    dmgs = [f"Starling-{version}-{target}.dmg" for target in MACOS]
    # The same notarized app, zipped: what Peerly replaces itself with when it updates.
    updates = [f"Starling-{version}-{target}.zip" for target in MACOS]
    return ["install.sh", "install.ps1", *archives, *dmgs, *updates,
            *(name + ".sha256" for name in (*archives, *dmgs, *updates)),
            *(name + ".signing.json" for name in dmgs)]


def check_assets(folder, version):
    names = assets_for(version)
    for name in names:
        path = folder / name
        if not path.is_file() or path.is_symlink() or path.stat().st_size == 0:
            raise ReleaseError(f"missing or invalid release asset: {name}")
        if name.endswith((".tar.gz", ".zip", ".dmg")):
            with path.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            checksum = (folder / (name + ".sha256")).read_text().split()
            if checksum != [digest, name]:
                raise ReleaseError(f"checksum does not match the final artifact: {name}")
    teams = set()
    check_installer_pin(folder / "install.sh")
    for target in MACOS:
        name = f"Starling-{version}-{target}.dmg"
        metadata = json.loads((folder / (name + ".signing.json")).read_text())
        expected = {"product": "Starling", "version": version, "target": target,
                    "bundle_id": "com.starling.app", "engine_id": "com.starling.app.engine"}
        if any(metadata.get(key) != value for key, value in expected.items()):
            raise ReleaseError(f"signed artifact identity does not match this release: {name}")
        if not re.fullmatch(r"[A-Z0-9]{10}", metadata.get("team_id", "")):
            raise ReleaseError(f"invalid developer team: {name}")
        uuid.UUID(metadata.get("notarization_id", ""))
        if metadata.get("sha256") != (folder / (name + ".sha256")).read_text().split()[0]:
            raise ReleaseError(f"signing metadata checksum mismatch: {name}")
        update = f"Starling-{version}-{target}.zip"
        if metadata.get("zip_sha256") != (folder / (update + ".sha256")).read_text().split()[0]:
            raise ReleaseError(f"signing metadata checksum mismatch: {update}")
        teams.add(metadata["team_id"])
    if len(teams) != 1:
        raise ReleaseError("Starling installers must use the same developer team")
    return [str(folder / name) for name in names]


def remote_sha(repository, tag):
    ref = json.loads(run("gh", "api", f"repos/{repository}/git/ref/tags/{tag}").stdout)["object"]
    while ref["type"] == "tag":
        ref = json.loads(run("gh", "api", f"repos/{repository}/git/tags/{ref['sha']}").stdout)["object"]
    if ref["type"] != "commit":
        raise ReleaseError("release tag does not resolve to a commit")
    return ref["sha"]


def publish(tag, sha, folder, repository):
    version = release_version(tag)
    if not re.fullmatch(r"[0-9a-f]{40}", sha) or not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise ReleaseError("invalid release source identity")
    assets = check_assets(folder, version)
    if remote_sha(repository, tag) != sha:
        raise ReleaseError("release tag changed after validation")
    existing = run("gh", "release", "view", tag, "--repo", repository, "--json", "isDraft", allow_failure=True)
    if existing.returncode == 0:
        if not json.loads(existing.stdout)["isDraft"]:
            raise ReleaseError("release is already published; its assets will not be replaced")
    else:
        flags = ["--prerelease"] if "-" in version else []
        run("gh", "release", "create", tag, "--repo", repository, "--verify-tag", "--target", sha,
            "--draft", "--title", tag, "--generate-notes", *flags)
    run("gh", "release", "upload", tag, "--repo", repository, "--clobber", *assets)
    if remote_sha(repository, tag) != sha:
        raise ReleaseError("release tag changed during upload; release remains a draft")
    run("gh", "release", "edit", tag, "--repo", repository, "--verify-tag", "--draft=false",
        "--prerelease=" + str("-" in version).lower(), "--latest=" + str("-" not in version).lower())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="operation", required=True)
    validate_parser = commands.add_parser("validate")
    validate_parser.add_argument("--tag", default="")
    validate_parser.add_argument("--publish", choices=("true", "false"), default="false")
    validate_parser.add_argument("--source-output", type=Path)
    pin_parser = commands.add_parser("pin-installer")
    pin_parser.add_argument("--installer", required=True, type=Path)
    pin_parser.add_argument("--signing", required=True, type=Path)
    check_parser = commands.add_parser("check-assets")
    check_parser.add_argument("--assets", required=True, type=Path)
    check_parser.add_argument("--version", required=True)
    app_parser = commands.add_parser("prepare-app")
    for name in ("app", "source", "output"):
        app_parser.add_argument("--" + name, required=True, type=Path)
    app_parser.add_argument("--target", required=True, choices=MACOS)
    unpack_parser = commands.add_parser("unpack-app")
    for name in ("input", "source", "output"):
        unpack_parser.add_argument("--" + name, required=True, type=Path)
    unpack_parser.add_argument("--target", required=True, choices=MACOS)
    unpack_parser.add_argument("--version", required=True)
    unpack_parser.add_argument("--sha", required=True)
    publish_parser = commands.add_parser("publish")
    for name in ("tag", "sha", "assets", "repository"):
        publish_parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    try:
        if args.operation == "validate":
            values = validate(args.tag, args.publish == "true")
            if args.source_output:
                source_plan(values, args.source_output)
            print(json.dumps(values))
        elif args.operation == "pin-installer":
            if pin_installer(args.installer, args.signing) == "team":
                print("CLI builds use Developer ID team signing; installer stays unpinned")
            else:
                print("CLI installer retains its existing certificate pin")
        elif args.operation == "check-assets":
            check_assets(args.assets, args.version)
            print("All CLI and signed Starling assets verified")
        elif args.operation == "prepare-app":
            prepare_app(args.app, args.source, args.target, args.output)
            print("Unsigned app prepared for the trusted signer")
        elif args.operation == "unpack-app":
            unpack_app(args.input, args.source, args.target, args.version, args.sha, args.output)
            print("Unsigned app source and checksum verified; app safely unpacked")
        else:
            publish(args.tag, args.sha, Path(args.assets), args.repository)
            print(f"Published {args.tag} with all signed Starling installers and CLI assets")
    except (ReleaseError, ValueError, OSError, KeyError) as error:
        print(f"release: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
