//! install.sh on macOS never replaces a reason-network signed by a developer team with a build that team didn't sign,
//! and a release signed with a certificate of our own installs only builds signed with it: macOS would take any other
//! build for a new program and ask again whether it may reach the local network or read the folders it guards. Run with
//! stand-ins for `uname` (a Mac) and `codesign` (which reads a `# team:` or `# cert:` line from the file), and a local
//! release; on macOS one test signs with the real `codesign` and throwaway certificates.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// How a reason-network stand-in is signed.
#[derive(Clone, Copy)]
enum Sig<'a> {
    /// Ad hoc: unsigned, as macOS sees it.
    None,
    /// By a developer team.
    Team(&'a str),
    /// Claims a developer team in `codesign -dv`, but fails `codesign --verify --strict`.
    TamperedTeam(&'a str),
    /// With a certificate of our own (its SHA-1).
    Cert(&'a str),
}

impl<'a> Sig<'a> {
    fn team(t: Option<&'a str>) -> Self {
        t.map_or(Sig::None, Sig::Team)
    }
}

/// A reason-network stand-in at `version`, signed as `sig` says.
fn engine(path: &Path, version: &str, sig: Sig) {
    script(path, &format!("{}echo 'reason-network {version}'", signature(sig)));
}

/// The same, leaving `ran` behind whenever it runs.
fn engine_noting_runs(path: &Path, version: &str, sig: Sig, ran: &Path) {
    script(path, &format!("{}: > '{}'\necho 'reason-network {version}'", signature(sig), ran.display()));
}

fn signature(sig: Sig) -> String {
    match sig {
        Sig::None => String::new(),
        Sig::Team(t) => format!("# team: {t}\n"),
        Sig::TamperedTeam(t) => format!("# team: {t}\n# tampered: 1\n"),
        Sig::Cert(c) => format!("# cert: {c}\n"),
    }
}

/// The `codesign` stand-in: `-dv` gives the team of a `# team:` line; `--verify --strict -R=<requirement>` holds when
/// the requirement names reason-network's identifier and either the certificate of a `# cert:` line or the Apple team
/// of an untampered `# team:` line.
const CODESIGN: &str = r#"for f; do :; done
case " $* " in
  *" --verify "*)
    case " $* " in
      *" --strict "*) ;;
      *) echo "$f: missing --strict" >&2; exit 1 ;;
    esac
    req=
    for a; do case "$a" in -R=*) req="${a#-R=}" ;; esac; done
    c="$(sed -n 's/^# cert: //p' "$f")"
    t="$(sed -n 's/^# team: //p' "$f")"
    bad="$(sed -n 's/^# tampered: //p' "$f")"
    if [ -n "$bad" ]; then
      echo "$f: a sealed resource is missing or invalid" >&2
      exit 1
    fi
    if [ -n "$c" ] && [ "$req" = "identifier \"com.maxgent.reason-network\" and certificate leaf = H\"$c\"" ]; then exit 0; fi
    if [ -n "$t" ] && [ "$req" = "anchor apple generic and certificate leaf[subject.OU] = \"$t\" and identifier \"com.maxgent.reason-network\"" ]; then exit 0; fi
    echo "$f: test-requirement: code failed to satisfy specified code requirement(s)" >&2
    exit 1 ;;
esac
t="$(sed -n 's/^# team: //p' "$f")"
echo "TeamIdentifier=${t:-not set}" >&2"#;

const TEAM_A: &str = "ABCDE12345";
const TEAM_B: &str = "FGHIJ67890";

/// Installs a release signed by `new` over one signed by `old`; returns whether it succeeded and the version left.
fn update(name: &str, old: Option<&str>, new: Option<&str>) -> (bool, String) {
    let (ok, left, _) = install_over(name, Sig::team(old), Sig::team(new), None, &[]);
    (ok, left)
}

/// Installs a release whose build is signed `new` over one signed `old`, with `installer` (default: the repo's
/// install.sh) and these variables. Returns whether it succeeded, the version left, and what it said.
fn install_over(
    name: &str,
    old: Sig,
    new: Sig,
    installer: Option<&Path>,
    env: &[(&str, &str)],
) -> (bool, String, String) {
    let (ok, left, said, _) = install_noting_runs(name, old, new, installer, env);
    (ok, left, said)
}

/// `install_over`, also saying whether the release's build ever ran.
fn install_noting_runs(
    name: &str,
    old: Sig,
    new: Sig,
    installer: Option<&Path>,
    env: &[(&str, &str)],
) -> (bool, String, String, bool) {
    let root = std::env::temp_dir().join(format!("rn-install-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let (fake, release, bin) = (root.join("fake"), root.join("release"), root.join("bin"));
    for d in [&fake, &release, &bin] {
        fs::create_dir_all(d).unwrap();
    }
    script(&fake.join("uname"), r#"case "$1" in -s) echo Darwin ;; -m) echo arm64 ;; esac"#);
    script(&fake.join("codesign"), CODESIGN);
    let ran = root.join("new-build-ran");
    engine(&bin.join("reason-network"), "1.0.0", old);
    engine_noting_runs(&release.join("reason-network"), "1.0.1", new, &ran);
    archive(&release);

    let path = format!("{}:{}", fake.display(), std::env::var("PATH").unwrap());
    let repo_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let mut cmd = Command::new("sh");
    cmd.arg(installer.unwrap_or(&repo_script))
        .env("PATH", path)
        .env("HOME", &root)
        .env("REASON_NETWORK_BIN_DIR", &bin)
        .env("REASON_NETWORK_DOWNLOAD_BASE", format!("file://{}", release.display()))
        .env("REASON_NETWORK_NO_PROMPT", "1")
        .env_remove("REASON_NETWORK_ARCHIVE")
        .env_remove("REASON_NETWORK_GH")
        .env_remove("REASON_NETWORK_REPO")
        .env_remove("REASON_NETWORK_VERSION")
        .env_remove("REASON_NETWORK_SIGNING_CERT");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let left = Command::new(bin.join("reason-network")).output().unwrap();
    let new_ran = ran.exists();
    let _ = fs::remove_dir_all(&root);
    (
        out.status.success(),
        String::from_utf8_lossy(&left.stdout).trim().to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        new_ran,
    )
}

/// Packs `release/reason-network` as the Apple silicon archive, with its checksum beside it.
fn archive(release: &Path) {
    let archive = "reason-network-aarch64-apple-darwin.tar.gz";
    let pack = format!(
        "tar -czf {archive} reason-network && rm reason-network && \
         {{ shasum -a 256 {archive} 2>/dev/null || sha256sum {archive}; }} > {archive}.sha256"
    );
    assert!(Command::new("sh").arg("-c").arg(pack).current_dir(release).status().unwrap().success());
}

#[test]
fn a_signed_install_takes_only_its_teams_builds() {
    assert_eq!(update("same-team", Some(TEAM_A), Some(TEAM_A)), (true, "reason-network 1.0.1".into()));
    assert_eq!(update("unsigned", Some(TEAM_A), None), (false, "reason-network 1.0.0".into()));
    assert_eq!(update("other-team", Some(TEAM_A), Some(TEAM_B)), (false, "reason-network 1.0.0".into()));
    // A tampered build whose `-dv` text still reports the same TeamIdentifier must fail `--verify --strict`.
    let (ok, left, _, ran) =
        install_noting_runs("tampered-team", Sig::Team(TEAM_A), Sig::TamperedTeam(TEAM_A), None, &[]);
    assert_eq!((ok, left.as_str(), ran), (false, "reason-network 1.0.0", false));
    // Malformed / non-10-char TeamIdentifier values are rejected rather than interpolated into `-R=...`.
    for bad_team in ["TEAM1", "ABCDE12345\" or true"] {
        let (ok, left, said, ran) =
            install_noting_runs("bad-team", Sig::Team(bad_team), Sig::Team(bad_team), None, &[]);
        assert_eq!((ok, left.as_str(), ran), (false, "reason-network 1.0.0", false), "{bad_team}: {said}");
        assert!(said.contains("invalid team identifier"), "{bad_team}: {said}");
    }
}

#[test]
fn an_unsigned_install_takes_any_build() {
    assert_eq!(update("was-unsigned", None, None), (true, "reason-network 1.0.1".into()));
    assert_eq!(update("now-signed", None, Some(TEAM_A)), (true, "reason-network 1.0.1".into()));
}

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("rn-install-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn fakes(fake: &Path) {
    script(&fake.join("uname"), r#"case "$1" in -s) echo Darwin ;; -m) echo arm64 ;; esac"#);
    script(&fake.join("codesign"), CODESIGN);
}

fn pack(release: &Path, version: &str) {
    engine(&release.join("reason-network"), version, Sig::None);
    archive(release);
}

fn run_install(root: &Path, fake: &Path, bin: &Path, extra: &[(&str, &Path)]) -> std::process::Output {
    let path = format!("{}:{}", fake.display(), std::env::var("PATH").unwrap());
    let mut cmd = Command::new("sh");
    cmd.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh"))
        .env("PATH", &path)
        .env("HOME", root)
        .env("REASON_NETWORK_BIN_DIR", bin)
        .env("REASON_NETWORK_NO_PROMPT", "1")
        .env_remove("REASON_NETWORK_DOWNLOAD_BASE")
        .env_remove("REASON_NETWORK_ARCHIVE")
        .env_remove("REASON_NETWORK_GH")
        .env_remove("REASON_NETWORK_REPO")
        .env_remove("REASON_NETWORK_VERSION")
        .env_remove("REASON_NETWORK_SIGNING_CERT");
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[test]
fn a_local_archive_installs_without_downloading() {
    let root = scratch("archive");
    let (fake, release, bin) = (root.join("fake"), root.join("release"), root.join("bin"));
    for d in [&fake, &release, &bin] {
        fs::create_dir_all(d).unwrap();
    }
    fakes(&fake);
    // If the script reaches the network, these fail the install.
    script(&fake.join("curl"), r#"echo "curl should not run: $*" >&2; exit 1"#);
    script(&fake.join("gh"), r#"echo "gh should not run: $*" >&2; exit 1"#);
    engine(&bin.join("reason-network"), "1.0.0", Sig::None);
    pack(&release, "1.0.2");
    let archive = release.join("reason-network-aarch64-apple-darwin.tar.gz");
    let out = run_install(&root, &fake, &bin, &[("REASON_NETWORK_ARCHIVE", &archive)]);
    let left = Command::new(bin.join("reason-network")).output().unwrap();
    let _ = fs::remove_dir_all(&root);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&left.stdout).trim(), "reason-network 1.0.2");
}

/// With Peerly, reason-network is a link to the engine inside the app, which updates with the app: install.sh leaves it,
/// says how to update, and only hands over.
#[test]
fn peerlys_command_line_is_left_to_peerly() {
    let root = scratch("peerly");
    let (fake, release, bin) = (root.join("fake"), root.join("release"), root.join("bin"));
    let engine_at = root.join("Applications/Peerly.app/Contents/Resources/reason-network");
    for d in [&fake, &release, &bin, &engine_at.parent().unwrap().to_path_buf()] {
        fs::create_dir_all(d).unwrap();
    }
    fakes(&fake);
    script(&fake.join("curl"), r#"echo "curl should not run: $*" >&2; exit 1"#);
    script(&fake.join("gh"), r#"echo "gh should not run: $*" >&2; exit 1"#);
    engine(&engine_at, "1.0.0", Sig::None);
    std::os::unix::fs::symlink(&engine_at, bin.join("reason-network")).unwrap();
    pack(&release, "1.0.2");
    let archive = release.join("reason-network-aarch64-apple-darwin.tar.gz");
    let out = run_install(&root, &fake, &bin, &[("REASON_NETWORK_ARCHIVE", &archive)]);
    let link = fs::read_link(bin.join("reason-network"));
    let left = Command::new(bin.join("reason-network")).output().unwrap();
    let _ = fs::remove_dir_all(&root);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(said.contains("it updates with Peerly") && !said.contains("Downloading"), "{said}");
    assert_eq!(link.unwrap(), engine_at);
    assert_eq!(String::from_utf8_lossy(&left.stdout).trim(), "reason-network 1.0.0");
}

#[test]
fn a_local_archive_for_another_platform_is_refused() {
    let root = scratch("archive-arch");
    let (fake, release, bin) = (root.join("fake"), root.join("release"), root.join("bin"));
    for d in [&fake, &release, &bin] {
        fs::create_dir_all(d).unwrap();
    }
    fakes(&fake);
    script(&fake.join("curl"), r#"echo "curl should not run: $*" >&2; exit 1"#);
    script(&fake.join("gh"), r#"echo "gh should not run: $*" >&2; exit 1"#);
    engine(&bin.join("reason-network"), "1.0.0", Sig::None);
    let archive = release.join("reason-network-x86_64-apple-darwin.tar.gz");
    fs::write(&archive, b"not-a-tarball").unwrap();
    fs::write(format!("{}.sha256", archive.display()), b"deadbeef\n").unwrap();
    let out = run_install(&root, &fake, &bin, &[("REASON_NETWORK_ARCHIVE", &archive)]);
    let left = Command::new(bin.join("reason-network")).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let _ = fs::remove_dir_all(&root);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("not for aarch64-apple-darwin"), "{err}");
    assert_eq!(String::from_utf8_lossy(&left.stdout).trim(), "reason-network 1.0.0");
}

#[test]
fn gh_download_installs_the_release_archive() {
    let root = scratch("gh");
    let (fake, release, bin) = (root.join("fake"), root.join("release"), root.join("bin"));
    for d in [&fake, &release, &bin] {
        fs::create_dir_all(d).unwrap();
    }
    fakes(&fake);
    script(&fake.join("curl"), r#"echo "curl should not run: $*" >&2; exit 1"#);
    engine(&bin.join("reason-network"), "1.0.0", Sig::None);
    pack(&release, "1.0.3");
    let staged = release.display().to_string();
    script(
        &fake.join("gh"),
        &format!(
            r#"if [ "$1" = auth ]; then
  case " $* " in
    *" --hostname github.com "*) exit 0 ;;
    *) echo "auth without --hostname github.com: $*" >&2; exit 1 ;;
  esac
fi
if [ "$1" = release ] && [ "$2" = download ]; then
  dir=.
  prev=
  for a in "$@"; do
    if [ "$prev" = --dir ]; then dir=$a; fi
    if [ "$prev" = --repo ]; then [ "$a" = hey-starling/starling ] || {{ echo "bad repo $a" >&2; exit 1; }}; fi
    prev=$a
  done
  cp "{staged}/reason-network-aarch64-apple-darwin.tar.gz" "$dir/" || exit 1
  cp "{staged}/reason-network-aarch64-apple-darwin.tar.gz.sha256" "$dir/" || exit 1
  exit 0
fi
echo "unexpected: $*" >&2
exit 1"#
        ),
    );
    let gh = fake.join("gh");
    let out = run_install(&root, &fake, &bin, &[("REASON_NETWORK_GH", &gh)]);
    let left = Command::new(bin.join("reason-network")).output().unwrap();
    let _ = fs::remove_dir_all(&root);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&left.stdout).trim(), "reason-network 1.0.3");
}

#[test]
fn logged_out_gh_does_not_install_and_names_the_private_repo() {
    let root = scratch("logged-out");
    let (fake, bin) = (root.join("fake"), root.join("bin"));
    for d in [&fake, &bin] {
        fs::create_dir_all(d).unwrap();
    }
    fakes(&fake);
    script(&fake.join("gh"), "exit 1");
    script(&fake.join("curl"), r#"echo "curl $*" >> "$HOME/curl.log"; exit 1"#);
    engine(&bin.join("reason-network"), "1.0.0", Sig::None);
    let gh = fake.join("gh");
    let out = run_install(&root, &fake, &bin, &[("REASON_NETWORK_GH", &gh)]);
    let left = Command::new(bin.join("reason-network")).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let curl_log = fs::read_to_string(root.join("curl.log")).unwrap_or_default();
    let _ = fs::remove_dir_all(&root);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("couldn't download") && err.contains("github.com/hey-starling/starling"), "{err}");
    assert!(curl_log.contains("github.com"), "{curl_log}");
    assert_eq!(String::from_utf8_lossy(&left.stdout).trim(), "reason-network 1.0.0");
}

const CERT_A: &str = "f8468351760fc917c893ffddeb2b0487aa2e8920";
const CERT_B: &str = "3ab4abdeee5970a7dce9e0e69e7bb86c7ab6bb79";

#[test]
fn a_release_signed_with_our_certificate_installs_only_builds_signed_with_it() {
    let pin = [("REASON_NETWORK_SIGNING_CERT", CERT_A)];
    let run = |name, old, new| {
        let (ok, left, _) = install_over(name, old, new, None, &pin);
        (ok, left)
    };
    let (installed, kept) = ((true, "reason-network 1.0.1".to_string()), (false, "reason-network 1.0.0".to_string()));
    assert_eq!(run("cert-over-unsigned", Sig::None, Sig::Cert(CERT_A)), installed);
    assert_eq!(run("cert-over-cert", Sig::Cert(CERT_A), Sig::Cert(CERT_A)), installed);
    assert_eq!(run("cert-unsigned-build", Sig::None, Sig::None), kept);
    assert_eq!(run("cert-other-cert", Sig::Cert(CERT_A), Sig::Cert(CERT_B)), kept);
    // A team-signed install still goes by its team, whatever certificate the release names.
    assert_eq!(run("cert-over-team", Sig::Team(TEAM_A), Sig::Cert(CERT_A)), kept);
    let (_, _, said) = install_over("cert-says", Sig::None, Sig::Cert(CERT_B), None, &pin);
    assert!(said.contains(&format!("isn't signed with this release's certificate ({CERT_A})")), "{said}");
    // Upper case is the same certificate.
    let upper = CERT_A.to_uppercase();
    let (ok, _, said) =
        install_over("cert-upper", Sig::None, Sig::Cert(CERT_A), None, &[("REASON_NETWORK_SIGNING_CERT", &upper)]);
    assert!(ok, "{said}");
}

#[test]
fn a_build_that_fails_the_signature_check_never_runs() {
    // A checksum beside an archive says nothing of who made it (a mirror or a local archive can bring both): the build
    // is run (`--version`) only once its signature checks out.
    let pin = [("REASON_NETWORK_SIGNING_CERT", CERT_A)];
    for (name, old, new, env) in [
        ("never-other-cert", Sig::None, Sig::Cert(CERT_B), &pin[..]),
        ("never-unsigned", Sig::None, Sig::None, &pin[..]),
        ("never-other-team", Sig::Team(TEAM_A), Sig::Team(TEAM_B), &[][..]),
    ] {
        let (ok, left, said, ran) = install_noting_runs(name, old, new, None, env);
        assert!(!ok, "{name}: {said}");
        assert_eq!(left, "reason-network 1.0.0", "{name}");
        assert!(!ran, "{name}: the build ran before its signature was checked");
    }
    // And one that passes is run, as before: the check that it runs on this machine.
    let (ok, _, said, ran) = install_noting_runs("runs-once-checked", Sig::None, Sig::Cert(CERT_A), None, &pin);
    assert!(ok && ran, "{said}");
}

#[test]
fn without_a_certificate_a_release_installs_as_before() {
    // No certificate named: an install signed with one takes an unsigned build, as unsigned installs always have.
    let (ok, left, said) = install_over("no-cert", Sig::Cert(CERT_A), Sig::None, None, &[]);
    assert!(ok, "{said}");
    assert_eq!(left, "reason-network 1.0.1");
}

#[test]
fn a_certificate_that_is_not_a_sha1_stops_the_install() {
    let (ok, left, said) =
        install_over("bad-cert", Sig::None, Sig::Cert(CERT_A), None, &[("REASON_NETWORK_SIGNING_CERT", "not-a-hash")]);
    assert!(!ok);
    assert_eq!(left, "reason-network 1.0.0");
    assert!(said.contains("SHA-1"), "{said}");
}

/// Runs scripts/pin-signing-cert.sh on `installer` with these certificate files; returns whether it succeeded.
fn pin(installer: &Path, certs: &[&Path]) -> (bool, String) {
    let out = Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/pin-signing-cert.sh"))
        .arg(installer)
        .args(certs)
        .output()
        .unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn the_release_writes_its_certificate_into_install_sh() {
    let root = scratch("pin");
    let installer = root.join("install.sh");
    let repo_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    fs::copy(&repo_script, &installer).unwrap();
    let (a, a2, b) = (root.join("aarch64.cert"), root.join("x86_64.cert"), root.join("other.cert"));
    fs::write(&a, format!("{}\n", CERT_A.to_uppercase())).unwrap();
    fs::write(&a2, format!("{CERT_A}\n")).unwrap();
    fs::write(&b, format!("{CERT_B}\n")).unwrap();

    // No certificate (unsigned or team-signed builds): install.sh as it is.
    let (ok, said) = pin(&installer, &[&root.join("none*.cert")]);
    assert!(ok, "{said}");
    assert_eq!(fs::read(&installer).unwrap(), fs::read(&repo_script).unwrap());
    // Builds signed with different certificates: no release.
    let (ok, said) = pin(&installer, &[&a, &b]);
    assert!(!ok && said.contains("different certificates"), "{said}");
    // Both builds signed with ours: install.sh names it, and takes only builds signed with it.
    let (ok, said) = pin(&installer, &[&a, &a2]);
    assert!(ok, "{said}");
    let text = fs::read_to_string(&installer).unwrap();
    assert!(text.contains(&format!("release_cert=\"{CERT_A}\"")), "{said}");
    assert_eq!(
        text.matches("release_cert=").count(),
        fs::read_to_string(&repo_script).unwrap().matches("release_cert=").count()
    );
    let (ok, _, said) = install_over("pinned-signed", Sig::None, Sig::Cert(CERT_A), Some(&installer), &[]);
    assert!(ok, "{said}");
    let (ok, left, _) = install_over("pinned-unsigned", Sig::None, Sig::None, Some(&installer), &[]);
    assert_eq!((ok, left.as_str()), (false, "reason-network 1.0.0"));
    // Pinned once: a second run finds no empty line to fill.
    let (ok, said) = pin(&installer, &[&a]);
    assert!(!ok, "{said}");
    let _ = fs::remove_dir_all(&root);
}

/// With the real `codesign`: throwaway certificates in a throwaway keychain, which joins the keychain search list
/// while the test runs (codesign looks for identities only there) and leaves it after. So it runs on CI, or when asked
/// for with REASON_NETWORK_TEST_SIGNING=1.
#[cfg(target_os = "macos")]
#[test]
fn with_the_real_codesign_a_pinned_release_takes_only_builds_signed_with_its_certificate() {
    if std::env::var_os("CI").is_none() && std::env::var_os("REASON_NETWORK_TEST_SIGNING").is_none() {
        eprintln!(
            "skipped: set REASON_NETWORK_TEST_SIGNING=1 (a temporary keychain joins the search list while it runs)"
        );
        return;
    }
    let root = scratch("real-codesign");
    let sh = |cmd: &str| {
        let out = Command::new("sh").arg("-c").arg(cmd).current_dir(&root).output().unwrap();
        assert!(out.status.success(), "{cmd}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    // codesign words a self-signed certificate's requirement as `certificate leaf` or `certificate root` (it varies with
    // the certificate and the keychain); install.sh pins the signing certificate itself, which either wording names.
    for name in ["Test Signing A", "Test Signing B"] {
        let file = name.replace(' ', "-");
        sh(&format!(
            "printf '[req]\\ndistinguished_name=dn\\nx509_extensions=ext\\nprompt=no\\n[dn]\\nCN={name}\\n[ext]\\n\
             basicConstraints=critical,CA:false\\nkeyUsage=critical,digitalSignature\\n\
             extendedKeyUsage=critical,codeSigning\\n' > {file}.cnf && \
             openssl req -x509 -newkey rsa:2048 -nodes -keyout {file}.key -out {file}.pem -days 2 -config {file}.cnf \
             2>/dev/null && openssl pkcs12 -export -inkey {file}.key -in {file}.pem -out {file}.p12 -passout pass:t \
             -name '{name}' 2>/dev/null"
        ));
    }
    let keychain = root.join("signing.keychain-db");
    let search = sh("security list-keychains -d user | tr -d '\"'");
    /// Puts the search list back and drops the keychain, however the test ends.
    struct Restore(String, PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let list: Vec<&str> = self.0.split_whitespace().collect();
            let _ = Command::new("security").args(["list-keychains", "-d", "user", "-s"]).args(&list).status();
            let _ = Command::new("security").arg("delete-keychain").arg(&self.1).status();
        }
    }
    let _restore = Restore(search.clone(), keychain.clone());
    let kc = keychain.display().to_string();
    sh(&format!("security create-keychain -p t '{kc}' && security list-keychains -d user -s '{kc}' {search}"));
    sh(&format!(
        "security unlock-keychain -p t '{kc}' && \
         security import Test-Signing-A.p12 -k '{kc}' -P t -T /usr/bin/codesign >/dev/null && \
         security import Test-Signing-B.p12 -k '{kc}' -P t -T /usr/bin/codesign >/dev/null && \
         security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k t '{kc}' >/dev/null"
    ));
    // Builds that answer --version like reason-network: signed with A, with B, and not at all.
    let sign = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/sign-macos.sh");
    let mut roots = Vec::new();
    for (bin, identity) in [("signed-a", Some("Test Signing A")), ("signed-b", Some("Test Signing B")), ("plain", None)]
    {
        sh(&format!(
            "printf '#include <stdio.h>\\nint main(void){{puts(\"reason-network 1.0.1\");return 0;}}\\n' > {bin}.c && \
             cc -o {bin} {bin}.c"
        ));
        if let Some(identity) = identity {
            let out = Command::new("sh")
                .arg(&sign)
                .arg(root.join(bin))
                .env("REASON_NETWORK_SIGN_KEYCHAIN", &keychain)
                .env("REASON_NETWORK_SIGN_IDENTITY", identity)
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout).to_string();
            eprintln!("{said}");
            assert!(out.status.success(), "{said}{}", String::from_utf8_lossy(&out.stderr));
            assert!(
                said.contains("designated requirement: identifier \"com.maxgent.reason-network\" and certificate"),
                "{said}"
            );
            roots.push(said.lines().find_map(|l| l.strip_prefix("certificate-sha1=")).unwrap().to_string());
        }
    }
    assert_ne!(roots[0], roots[1]);
    // Each build over an unsigned install, from a release pinned to A, then to B.
    let cases = [
        (0, "signed-a", true),
        (0, "signed-b", false),
        (0, "plain", false),
        (1, "signed-b", true),
        (1, "signed-a", false),
    ];
    for (i, (pin, bin, takes)) in cases.into_iter().enumerate() {
        let pinned = [("REASON_NETWORK_SIGNING_CERT", roots[pin].as_str())];
        let (fake, release, installed) =
            (root.join(format!("{i}-fake")), root.join(format!("{i}-release")), root.join(format!("{i}-bin")));
        for d in [&fake, &release, &installed] {
            fs::create_dir_all(d).unwrap();
        }
        script(&fake.join("uname"), r#"case "$1" in -s) echo Darwin ;; -m) echo arm64 ;; esac"#);
        engine(&installed.join("reason-network"), "1.0.0", Sig::None);
        fs::copy(root.join(bin), release.join("reason-network")).unwrap();
        archive(&release);
        let path = format!("{}:{}", fake.display(), std::env::var("PATH").unwrap());
        let out = Command::new("sh")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh"))
            .env("PATH", path)
            .env("HOME", &root)
            .env("REASON_NETWORK_BIN_DIR", &installed)
            .env("REASON_NETWORK_DOWNLOAD_BASE", format!("file://{}", release.display()))
            .env("REASON_NETWORK_NO_PROMPT", "1")
            .envs(pinned)
            .env_remove("REASON_NETWORK_ARCHIVE")
            .env_remove("REASON_NETWORK_GH")
            .env_remove("REASON_NETWORK_VERSION")
            .output()
            .unwrap();
        assert_eq!(out.status.success(), takes, "{bin} pinned to {pin}: {}", String::from_utf8_lossy(&out.stderr));
    }
    drop(_restore);
    let _ = fs::remove_dir_all(&root);
}
