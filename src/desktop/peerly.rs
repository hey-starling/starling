//! Peerly, the signed macOS app that carries this engine. On a Mac with it, the engine inside the app is the only one:
//! the command line (`~/.local/bin/reason-network`) is a link to it, the login service runs it, and Peerly shows the
//! menu bar icon and the island while it is open. An update replaces the whole app (`install`), so the command line,
//! the daemon and the island all move to the new version together: one way to update, whichever of them asks.
//!
//! Quitting Peerly only takes the icon and the island away; the daemon goes on under the login service.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use anyhow::{Result, anyhow, bail};
use std::path::{Path, PathBuf};

/// Starling's bundle identifier.
pub const BUNDLE_ID: &str = "com.starling.app";
/// Where the engine is inside the app.
const ENGINE: &str = "Contents/Resources/starling";
/// The command line's starling from before Starling.app, kept beside Starling's data when the link takes its place.
const KEPT: &str = "starling.before-app";

/// The Peerly app this engine is inside (its `.app`), if it is: none for any other install, nor for other apps
/// carrying a copy (a local preview build has an identifier of its own).
pub fn app() -> Option<PathBuf> {
    static APP: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let exe = crate::util::current_exe().ok()?;
        app_of(&exe.canonicalize().unwrap_or(exe))
    })
    .clone()
}

/// The app `exe` is the engine of, when it is `<X>.app/Contents/Resources/reason-network` and that app is Peerly.
fn app_of(exe: &Path) -> Option<PathBuf> {
    let app = exe.ancestors().nth(3)?;
    if !app.extension().is_some_and(|e| e == "app") || app.join(ENGINE) != exe {
        return None;
    }
    let info = std::fs::read_to_string(app.join("Contents/Info.plist")).ok()?;
    (plist_string(&info, "CFBundleIdentifier")? == BUNDLE_ID).then(|| app.to_path_buf())
}

/// The string `key` has in an XML property list (`<key>K</key>` and, after only white space, `<string>V</string>`).
fn plist_string(text: &str, key: &str) -> Option<String> {
    let after = &text[text.find(&format!("<key>{key}</key>"))? + key.len() + 11..];
    let value = after.trim_start().strip_prefix("<string>")?;
    Some(value[..value.find("</string>")?].to_string())
}

/// The command line's path: install.sh's default, and what the agents' hooks and tools were set up with.
fn cli_path() -> PathBuf {
    crate::paths::user_home().join(".local/bin").join(crate::AGENT_NAME)
}

/// The command line's path, when it is a link to this engine (Peerly's): what setup puts in the agents' configs and the
/// login service, as `start` does, so neither rewrites what the other wrote.
pub fn linked_cli() -> Option<PathBuf> {
    let engine = app()?.join(ENGINE);
    let cli = cli_path();
    (std::fs::read_link(&cli).ok()? == engine).then_some(cli)
}

/// The adopted desktop app is the message handler for the normal state directory.
pub fn message_app() -> Option<PathBuf> {
    if crate::paths::env_var_os("HOME").is_some() {
        return None;
    }
    linked_cli()?;
    app()
}

/// Dispatch a verified click to the native entry point, including its cold-start queue.
pub async fn open_message(id: &str) -> Result<()> {
    let lang = crate::i18n::resolve(crate::config::Config::read().language);
    let app = message_app().ok_or_else(|| {
        anyhow!(lang.pick(
            concat!("源电脑没有可用的 ", crate::brand!(), " 消息入口"),
            concat!("No ", crate::brand!(), " message entry point is available on this Mac"),
        ))
    })?;
    let url = crate::desktop::message_link::url(id)
        .ok_or_else(|| anyhow!(lang.pick("消息链接无效", "Invalid message link")))?;
    let status = tokio::process::Command::new("/usr/bin/open")
        .args(["-g", "-a"])
        .arg(app)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status()
        .await?;
    anyhow::ensure!(
        status.success(),
        "{}",
        lang.pick(
            concat!("无法把消息交给 ", crate::brand!()),
            concat!("Could not hand the message to ", crate::brand!()),
        )
    );
    Ok(())
}

/// Where Peerly keeps its own files (its launcher's log, and the command line from before it).
fn data_dir() -> PathBuf {
    crate::paths::user_home().join("Library/Application Support/Peerly")
}

/// Makes `cli` a link to `engine`. A program there before (the command line installed on its own) is copied into
/// `keep` first; the link then takes its place in one step, so a hook running it never finds nothing there. True if
/// anything changed.
#[cfg(unix)]
fn link_cli(engine: &Path, cli: &Path, keep: &Path) -> Result<bool> {
    if std::fs::read_link(cli).is_ok_and(|to| to == engine) {
        return Ok(false);
    }
    let dir = cli.parent().ok_or_else(|| anyhow!("{} has no folder", cli.display()))?;
    std::fs::create_dir_all(dir)?;
    if std::fs::symlink_metadata(cli).is_ok_and(|m| m.is_file()) {
        std::fs::create_dir_all(keep)?;
        std::fs::copy(cli, keep.join(KEPT))?;
    }
    let next = dir.join(format!(".{}.peerly", crate::AGENT_NAME));
    let _ = std::fs::remove_file(&next);
    std::os::unix::fs::symlink(engine, &next)?;
    std::fs::rename(&next, cli)?;
    Ok(true)
}

/// `reason-network peerly`, what Peerly runs as it opens: makes this engine the one on this Mac. The command line
/// becomes a link to it, a daemon of another reason-network stops (the login service starts this one in its place),
/// and the login service is installed if it isn't.
#[cfg(target_os = "macos")]
pub async fn start() -> Result<()> {
    let app = app().ok_or_else(|| anyhow!("this {} isn't the one inside {}", crate::CLI, crate::BRAND))?;
    let at = app.display().to_string();
    if at.starts_with("/Volumes/") || at.contains("/AppTranslocation/") {
        bail!(
            "{} is running from its disk image or from where it was downloaded: move it to Applications and open it there",
            crate::BRAND
        );
    }
    let cli = cli_path();
    if link_cli(&app.join(ENGINE), &cli, &data_dir())?
        || crate::takeover::holder(std::time::Duration::from_secs(2)).await.replaceable()
    {
        crate::stop_daemon().await;
    }
    crate::setup::install_login_service(&cli).await?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub async fn start() -> Result<()> {
    bail!("{} is macOS-only", crate::BRAND)
}

/// What stage a Peerly app update is in, reported to the daemon so Peerly can show spinner and progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallStage {
    Downloading(Option<u8>),
    Installing,
}

/// The release asset Peerly updates from on this Mac: the notarized app, zipped (`ditto -c -k --keepParent`).
pub(crate) fn asset(version: &str) -> String {
    let target = if cfg!(target_arch = "aarch64") { "aarch64-apple-darwin" } else { "x86_64-apple-darwin" };
    format!("Starling-{version}-{target}.zip")
}

/// Replaces Peerly (`app`) with the one of release `tag` (`version`, as it says it is). Only an app Apple notarized,
/// signed by the developer team that signed this one, with the same identifier, saying it is that version, whose
/// engine is newer than this one; and only whole: the new app is unpacked beside this one and moved into its place in
/// one step. Returns the version installed. The daemon restarting, and Peerly reopening, run it from there.
#[cfg(target_os = "macos")]
pub async fn install(
    app: &Path,
    tag: &str,
    version: &str,
    expected_bytes: Option<u64>,
    on_stage: impl Fn(InstallStage),
) -> Result<String> {
    use tokio::process::Command;
    {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "Downloading {} {tag}...", crate::BRAND);
        let _ = out.flush();
    }
    let team = team(&run(Command::new("codesign").arg("-dv").arg(app), "codesign", true).await?).ok_or_else(|| {
        anyhow!(
            "this {} isn't signed by a developer team, so no release can be checked against it: install a release",
            crate::BRAND
        )
    })?;
    let (dir, name) = match (app.parent(), app.file_name()) {
        (Some(d), Some(n)) => (d, n.to_string_lossy().to_string()),
        _ => bail!("{} is not an app's path", app.display()),
    };
    let stage = dir.join(format!(".{name}.update"));
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir(&stage).map_err(|e| anyhow!("can't write beside {} ({e})", app.display()))?;
    let result: Result<String> = async {
        let zip = asset(version);
        let gh = crate::daemon::update::gh_exe();
        let mut download = if crate::daemon::update::gh_logged_in(&gh).await {
            let mut cmd = Command::new(&gh);
            cmd.args(["release", "download", tag, "--repo", crate::REPO, "--pattern", &zip])
                .args(["--pattern", &format!("{zip}.sha256"), "--dir"])
                .arg(&stage)
                .env("GH_PROMPT_DISABLED", "1");
            cmd
        } else {
            let base = format!("https://github.com/{}/releases/download/{tag}", crate::REPO);
            let mut cmd = Command::new("sh");
            cmd.args([
                "-c",
                "curl -fsSL \"$1/$2\" -o \"$3/$2\" && curl -fsSL \"$1/$2.sha256\" -o \"$3/$2.sha256\"",
                "download",
                &base,
                &zip,
            ])
            .arg(&stage);
            cmd
        };
        let total = expected_bytes.filter(|&n| n > 0);
        on_stage(InstallStage::Downloading(total.map(|_| 0)));
        download_with_progress(&mut download, &stage, &zip, total, &on_stage).await?;
        on_stage(InstallStage::Installing);
        let sum = std::fs::read_to_string(stage.join(format!("{zip}.sha256")))?;
        if !sum_matches(&sum, &zip, &std::fs::read(stage.join(&zip))?) {
            bail!("{zip} doesn't match its checksum");
        }
        run(Command::new("ditto").args(["-x", "-k"]).arg(stage.join(&zip)).arg(stage.join("app")), "ditto", false)
            .await?;
        let new = stage.join("app/Starling.app");
        let info = std::fs::read_to_string(new.join("Contents/Info.plist"))?;
        let release_version =
            plist_string(&info, "StarlingReleaseVersion").or_else(|| plist_string(&info, "PeerlyReleaseVersion"));
        if plist_string(&info, "CFBundleIdentifier").as_deref() != Some(BUNDLE_ID)
            || release_version.as_deref() != Some(version)
        {
            bail!("{zip} isn't {} {version}", crate::BRAND);
        }
        let requirement = format!(
            "=anchor apple generic and certificate leaf[subject.OU] = \"{team}\" and identifier \"{BUNDLE_ID}\""
        );
        let mut verify = Command::new("codesign");
        verify.args(["--verify", "--deep", "--strict", "-R", &requirement]).arg(&new);
        run(&mut verify, "codesign --verify", false).await?;
        run(Command::new("/usr/sbin/spctl").args(["--assess", "--type", "execute"]).arg(&new), "Gatekeeper", false)
            .await?;
        let said = run(Command::new(new.join(ENGINE)).arg("--version"), "the new engine", false).await?;
        let installed = said.trim().rsplit(' ').next().unwrap_or_default().to_string();
        if !crate::daemon::update::newer(&installed, &crate::daemon::update::version()) {
            bail!("{} {version}'s engine is {installed:?}, not newer than this one; not installing it", crate::BRAND);
        }
        swap(app, &new, &dir.join(format!(".{name}.old")))?;
        Ok(installed)
    }
    .await;
    let _ = std::fs::remove_dir_all(&stage);
    result
}

#[cfg(not(target_os = "macos"))]
pub async fn install(
    _app: &Path,
    _tag: &str,
    _version: &str,
    _expected_bytes: Option<u64>,
    _on_stage: impl Fn(InstallStage),
) -> Result<String> {
    bail!("{} is macOS-only", crate::BRAND)
}

#[cfg(target_os = "macos")]
async fn download_with_progress(
    cmd: &mut tokio::process::Command,
    stage: &Path,
    zip: &str,
    expected_bytes: Option<u64>,
    on_stage: &impl Fn(InstallStage),
) -> Result<()> {
    let Some(total) = expected_bytes.filter(|&n| n > 0) else {
        run(cmd, "gh release download", false).await?;
        return Ok(());
    };
    let poll = async {
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(150));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last = 0u8;
        loop {
            tick.tick().await;
            let pct = download_percent(downloaded_bytes(stage, zip), total);
            if pct != last {
                last = pct;
                on_stage(InstallStage::Downloading(Some(pct)));
            }
        }
    };
    tokio::select! {
        res = run(cmd, "gh release download", false) => {
            res?;
            Ok(())
        }
        _ = poll => unreachable!(),
    }
}

fn download_percent(downloaded: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    downloaded.saturating_mul(100).checked_div(total).unwrap_or(0).min(100) as u8
}

fn downloaded_bytes(stage: &Path, zip: &str) -> u64 {
    if let Ok(meta) = std::fs::metadata(stage.join(zip)) {
        return meta.len();
    }
    std::fs::read_dir(stage)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_name().to_string_lossy().ends_with(".sha256"))
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// Runs `cmd` (`what`, for errors) with a time limit; its output, standard error with `stderr` (codesign -dv says what
/// it found there).
#[cfg(target_os = "macos")]
async fn run(cmd: &mut tokio::process::Command, what: &str, stderr: bool) -> Result<String> {
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(300), cmd.output())
        .await
        .map_err(|_| anyhow!("{what} took too long"))??;
    if !out.status.success() {
        bail!("{what} failed: {}", crate::util::one_line(String::from_utf8_lossy(&out.stderr).trim(), 300));
    }
    Ok(String::from_utf8_lossy(if stderr { &out.stderr } else { &out.stdout }).into_owned())
}

/// The developer team in `codesign -dv`'s output, unless it has none (`not set`: ad hoc, or a certificate of our own).
fn team(said: &str) -> Option<String> {
    let team = said.lines().find_map(|l| l.strip_prefix("TeamIdentifier="))?.trim();
    (!team.is_empty() && team != "not set").then(|| team.to_string())
}

/// Whether `sum` (a `.sha256` file: `<hex>  <name>`) is that of `bytes`, named `name`.
fn sum_matches(sum: &str, name: &str, bytes: &[u8]) -> bool {
    let digest: String =
        ring::digest::digest(&ring::digest::SHA256, bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect();
    sum.split_whitespace().collect::<Vec<_>>() == [digest.as_str(), name]
}

/// Moves `new` into `app`'s place, `app` aside to `old` first and then removed: either the new app is there or the one
/// before is. What runs from the one before keeps running until it restarts.
fn swap(app: &Path, new: &Path, old: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(old);
    std::fs::rename(app, old).map_err(|e| anyhow!("can't move {} aside ({e})", app.display()))?;
    if let Err(e) = std::fs::rename(new, app) {
        let _ = std::fs::rename(old, app);
        bail!("can't move the new {} into {} ({e})", crate::BRAND, app.display());
    }
    let _ = std::fs::remove_dir_all(old);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rn-peerly-{name}-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    /// An app at `dir/<name>` with that identifier and an engine; returns the engine's path.
    fn bundle(dir: &Path, name: &str, id: &str) -> PathBuf {
        let app = dir.join(name);
        std::fs::create_dir_all(app.join("Contents/Resources")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>CFBundleIdentifier</key>\n\t<string>{id}</string>\n\t<key>PeerlyReleaseVersion</key>\n\t<string>1.2.3</string>\n</dict>\n</plist>\n"
            ),
        )
        .unwrap();
        std::fs::write(app.join(ENGINE), "engine").unwrap();
        app.join(ENGINE)
    }

    #[test]
    fn only_the_engine_inside_peerly_is_peerlys() {
        let dir = scratch("app");
        let engine = bundle(&dir, "Starling.app", BUNDLE_ID);
        assert_eq!(app_of(&engine), Some(dir.join("Starling.app")));
        // Renamed, it is still Peerly.
        let renamed = bundle(&dir, "Peerly 2.app", BUNDLE_ID);
        assert_eq!(app_of(&renamed), Some(dir.join("Peerly 2.app")));
        // A local preview carrying a copy, a copy elsewhere in the app, the command line: not Peerly's.
        assert_eq!(app_of(&bundle(&dir, "Reason Island.app", "com.maxgent.reason-island.local")), None);
        let elsewhere = dir.join("Starling.app/Contents/MacOS/starling");
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        std::fs::write(&elsewhere, "engine").unwrap();
        assert_eq!(app_of(&elsewhere), None);
        assert_eq!(app_of(Path::new("/Users/alex/.local/bin/reason-network")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plist_string_is_the_one_right_after_its_key() {
        let text = "<dict>\n\t<key>CFBundleName</key>\n\t<string>Peerly</string>\n\t<key>PeerlyReleaseVersion</key>\n\t<string>1.0.17-rc.1</string>\n\t<key>LSMultipleInstancesProhibited</key>\n\t<true/>\n</dict>";
        assert_eq!(plist_string(text, "PeerlyReleaseVersion").as_deref(), Some("1.0.17-rc.1"));
        assert_eq!(plist_string(text, "CFBundleName").as_deref(), Some("Peerly"));
        assert_eq!(plist_string(text, "LSMultipleInstancesProhibited"), None);
        assert_eq!(plist_string(text, "CFBundleIdentifier"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_command_line_becomes_a_link_to_peerlys_engine_keeping_the_one_before() {
        let dir = scratch("link");
        let engine = bundle(&dir, "Starling.app", BUNDLE_ID);
        let (cli, keep) = (dir.join("bin/reason-network"), dir.join("Peerly"));
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        std::fs::write(&cli, "the command line on its own").unwrap();
        assert!(link_cli(&engine, &cli, &keep).unwrap());
        assert_eq!(std::fs::read_link(&cli).unwrap(), engine);
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "engine");
        assert_eq!(std::fs::read_to_string(keep.join(KEPT)).unwrap(), "the command line on its own");
        // Already linked: nothing to do, and the copy kept stays the one from before Peerly.
        assert!(!link_cli(&engine, &cli, &keep).unwrap());
        // A link to another app's engine (one moved or renamed since) is replaced, not kept.
        let other = bundle(&dir, "Peerly 2.app", BUNDLE_ID);
        assert!(link_cli(&other, &cli, &keep).unwrap());
        assert_eq!(std::fs::read_link(&cli).unwrap(), other);
        assert_eq!(std::fs::read_to_string(keep.join(KEPT)).unwrap(), "the command line on its own");
        // No command line yet: the link and its folder are made.
        let fresh = dir.join("fresh/bin/reason-network");
        assert!(link_cli(&engine, &fresh, &keep).unwrap());
        assert_eq!(std::fs::read_link(&fresh).unwrap(), engine);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_new_app_takes_the_old_ones_place_whole() {
        let dir = scratch("swap");
        bundle(&dir, "Starling.app", BUNDLE_ID);
        let new = dir.join("stage/Starling.app");
        std::fs::create_dir_all(new.join("Contents")).unwrap();
        std::fs::write(new.join("Contents/Info.plist"), "new").unwrap();
        let (app, old) = (dir.join("Starling.app"), dir.join(".Starling.app.old"));
        swap(&app, &new, &old).unwrap();
        assert_eq!(std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap(), "new");
        assert!(!old.exists() && !new.exists());
        // Nothing to move in: the app before stays.
        let err = swap(&app, &dir.join("stage/missing.app"), &old).unwrap_err().to_string();
        assert!(err.contains(&format!("can't move the new {}", crate::BRAND)), "{err}");
        assert_eq!(std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_download_is_checked_against_its_sum_and_name() {
        let bytes = b"Peerly";
        let hex = "f7a8c5a4f9f9e36f63ac5dbd6c39b5d70d2f9e7c66fa0cc8f2b26e1d0a3e4f2b";
        let real: String =
            ring::digest::digest(&ring::digest::SHA256, bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect();
        assert!(sum_matches(
            &format!("{real}  Starling-1.2.3-aarch64-apple-darwin.zip\n"),
            "Starling-1.2.3-aarch64-apple-darwin.zip",
            bytes
        ));
        assert!(!sum_matches(
            &format!("{real}  Starling-1.2.3-x86_64-apple-darwin.zip\n"),
            "Starling-1.2.3-aarch64-apple-darwin.zip",
            bytes
        ));
        assert!(!sum_matches(
            &format!("{hex}  Starling-1.2.3-aarch64-apple-darwin.zip\n"),
            "Starling-1.2.3-aarch64-apple-darwin.zip",
            bytes
        ));
    }

    #[test]
    fn only_a_developer_team_counts_as_one() {
        assert_eq!(
            team("Executable=/Applications/Starling.app\nTeamIdentifier=ABCDE12345\nSealed Resources version=2"),
            Some("ABCDE12345".into())
        );
        assert_eq!(team("Identifier=reason_network-ac5ad7c1e15aca5f\nTeamIdentifier=not set"), None);
        assert_eq!(team("code object is not signed at all"), None);
    }

    #[test]
    fn download_progress_tracks_zip_and_partial_files_without_checksums() {
        assert_eq!(download_percent(0, 0), 0);
        assert_eq!(download_percent(0, 100), 0);
        assert_eq!(download_percent(42, 100), 42);
        assert_eq!(download_percent(150, 100), 100);

        let dir = scratch("progress");
        let zip = "Starling-1.2.3-aarch64-apple-darwin.zip";
        std::fs::write(dir.join(format!("{zip}.sha256")), "checksum line\n").unwrap();
        assert_eq!(downloaded_bytes(&dir, zip), 0);
        std::fs::write(dir.join("download.part"), "1234").unwrap();
        assert_eq!(downloaded_bytes(&dir, zip), 4);
        std::fs::write(dir.join(zip), "1234567").unwrap();
        assert_eq!(downloaded_bytes(&dir, zip), 7);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
