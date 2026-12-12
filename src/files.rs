//! Files that go with a message: text, PDFs, images, Office documents and archives, read from paths on the sender's
//! computer, checked against the limits on both sides, and saved in the recipient's inbox folder
//! (`<state home>/inbox/<folder>/<name>`, the folder named by a local id, never the sender's), never executable and
//! never opened. The message names each by its size and BLAKE3 hash, so they are as authenticated as its text; their
//! bytes are kept by that hash in the blobs folder (`<state home>/inbox/blobs/<hash>`) on the way out and on the way in, and
//! the recipient's machine fetches them apart from the message (`network::net`). Small text may still go in the
//! message itself: older engines send and take nothing else.

use crate::{proto::Attachment, render};
use anyhow::{Context, Result, anyhow, bail};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::Read,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

/// A message's files come to at most this much, in at most this many.
pub const MAX_TOTAL: usize = 100 * 1024 * 1024;
pub const MAX_FILES: usize = 10;
/// Text carried in the message itself: a file, and a message's, at most. Every engine that takes files takes these.
pub const INLINE_FILE: usize = 256 * 1024;
pub const INLINE_TOTAL: usize = 512 * 1024;
/// A name is cut to this many characters and UTF-8 bytes (with any `-2` suffix), keeping its extension: every file
/// system takes it.
const MAX_NAME: usize = 100;
const MAX_NAME_BYTES: usize = 200;
/// What a machine's presence lists when its engine takes files. One that doesn't would drop them.
pub const FEATURE: &str = "files";
/// And when it fetches their bytes apart from the message, by their hash: any size and kind [`check`] allows. One that
/// doesn't takes only text in the message itself.
pub const STREAMS: &str = "file-streams";
/// The folder in the inbox folder that keeps the bytes of files on their way, by their hash.
pub const BLOBS: &str = "blobs";
/// A message's files are kept for a day once it was read, and at most a week unread.
pub const KEEP_MS: i64 = 86_400_000;
pub const KEEP_UNREAD_MS: i64 = 7 * 86_400_000;
/// A message held for its person's approval (with or without files) expires after 24 hours unapproved.
pub const KEEP_HELD_MS: i64 = 24 * 3_600_000;
/// The most this machine keeps of teammates' files (saved, and held for approval), and takes from one person in an
/// hour. Past either, a teammate's machine is asked to retry later.
pub const QUOTA_TOTAL: usize = 2 * 1024 * 1024 * 1024;
pub const QUOTA_SENDER_HOUR: usize = 500 * 1024 * 1024;
/// And keeps at most this much from one person, so no teammate can take all of it.
pub const QUOTA_SENDER_KEPT: usize = 1024 * 1024 * 1024;
/// Bytes no message or held message names any more stay in the blobs folder this long (a send on its way to the
/// daemon, a message its machine asked to send again); half-fetched ones as long as an unread message's files.
pub const KEEP_BLOB_MS: i64 = 3_600_000;

const KINDS: &str = "text, PDFs, images, Office documents and archives (zip, tar, gz, 7z) can be sent";
const TEXT_ONLY: &str = "only text goes in a message itself (markdown, source code, JSON, logs, config)";

/// Where an agent's `send_message` may read files from: its own folder (its repository, or where it works), and none of
/// that folder's hidden files or folders, nor anything under the places that hold credentials or Reason Network's state.
/// It keeps a prompt-injected agent from mailing out what its harness wouldn't let it read.
pub struct Confine {
    root: PathBuf,
    forbidden: Vec<PathBuf>,
    /// The projects the person registered, if what is sent must be in one.
    projects: Option<crate::config::Config>,
}

impl Confine {
    pub fn new(root: &Path, home: &Path, state: &Path) -> Result<Confine> {
        let root = std::fs::canonicalize(root).map_err(|_| anyhow!("can't find this session's folder"))?;
        let real_home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
        // The home folder, or a folder holding it (`/`, `/Users`), is everything the person has, not a project.
        if root.parent().is_none() || real_home.starts_with(&root) {
            bail!(
                "this session works in {}, not a project folder: start the session in a project folder to send files",
                root.display()
            );
        }
        let mut refused =
            vec![home.join(".config"), home.join(".ssh"), home.join(".aws"), home.join("Library"), state.to_path_buf()];
        refused.extend(["APPDATA", "LOCALAPPDATA"].iter().filter_map(std::env::var_os).map(PathBuf::from));
        let forbidden = refused.iter().map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())).collect();
        Ok(Confine { root, forbidden, projects: None })
    }

    /// Nothing from outside the projects `cfg` registers, either.
    pub fn with_projects(self, cfg: crate::config::Config) -> Confine {
        Confine { projects: Some(cfg), ..self }
    }

    /// The real file at `path` (symlinks resolved), if it may be sent.
    fn allow(&self, given: &str, path: &Path) -> Result<PathBuf> {
        let real = std::fs::canonicalize(path).map_err(|_| anyhow!("can't read {given}"))?;
        let Ok(inside) = real.strip_prefix(&self.root) else {
            bail!(
                "{given} is outside this session's folder ({}); send_message sends files from there only",
                self.root.display()
            );
        };
        let checked = strip_worktree_prefix(inside);
        let hidden =
            checked.components().any(|c| matches!(c, Component::Normal(n) if n.to_string_lossy().starts_with('.')));
        if hidden {
            bail!(
                "{given} is a hidden file or in a hidden folder, which often hold secrets; send_message doesn't send those"
            );
        }
        if self.projects.as_ref().is_some_and(|p| p.unregistered(&real.display().to_string())) {
            return Err(outside_projects(given));
        }
        if self.forbidden.iter().any(|f| real.starts_with(f)) {
            bail!(
                "{given} is where credentials or {}'s own state are kept; send_message doesn't send those",
                crate::BRAND
            );
        }
        Ok(real)
    }
}

fn strip_worktree_prefix(inside: &Path) -> &Path {
    let mut comps = inside.components();
    let Some(Component::Normal(dir)) = comps.next() else {
        return inside;
    };
    let dir = dir.to_string_lossy();
    if !matches!(dir.as_ref(), ".starling-worktrees" | ".peerly-worktrees" | ".worktrees") {
        return inside;
    }
    let Some(Component::Normal(wt)) = comps.next() else {
        return inside;
    };
    if wt.to_string_lossy().starts_with('.') {
        return inside;
    }
    let rest = comps.as_path();
    if rest.as_os_str().is_empty() { inside } else { rest }
}

fn outside_projects(given: &str) -> anyhow::Error {
    anyhow!("{given} isn't in a project your user registered with {}; files aren't sent from there", crate::BRAND)
}

/// Takes the files at `paths` (relative ones from `cwd`) for a message: anywhere, for a person's own `send --file`.
/// Their bytes are copied into `blobs`, so what is sent is what was there now, whatever becomes of the files.
pub fn read(paths: &[String], cwd: &Path, blobs: &Path) -> Result<Vec<Attachment>> {
    read_from(paths, cwd, None, blobs)
}

/// The same, only from where `confine` allows: for an agent's `send_message` and `send --file`.
pub fn read_within(paths: &[String], cwd: &Path, confine: &Confine, blobs: &Path) -> Result<Vec<Attachment>> {
    read_from(paths, cwd, Some(confine), blobs)
}

fn read_from(paths: &[String], cwd: &Path, confine: Option<&Confine>, blobs: &Path) -> Result<Vec<Attachment>> {
    if paths.len() > MAX_FILES {
        bail!(too_many(paths.len()));
    }
    let mut files = Vec::new();
    let mut total = 0;
    for p in paths {
        let mut path = cwd.join(p);
        if let Some(c) = confine {
            path = c.allow(p, &path)?;
        }
        // Asked before opening, too: Windows doesn't open a folder at all ("Access is denied"), which would hide why.
        if std::fs::metadata(&path).is_ok_and(|m| !m.is_file()) {
            bail!("{p} is not a file");
        }
        let file = std::fs::File::open(&path).map_err(|e| anyhow!("can't read {p}: {e}"))?;
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            bail!("{p} is not a file");
        }
        let name = path.file_name().map_or_else(|| p.clone(), |n| n.to_string_lossy().into_owned());
        // However big it says it is (or grows to), no more than what is left of the limit and a byte is read.
        let (size, hash) = stage(p, &name, file, blobs, MAX_TOTAL - total)?;
        total += size as usize;
        files.push(Attachment { name, size: Some(size), hash: Some(hash), ..Default::default() });
    }
    check(files)
}

/// Copies `from` into `blobs` under its hash, which it returns with its size, if it is a kind of file that can be sent
/// (as `name` says it is) of at most `room` bytes. `given` is what its sender called it.
fn stage(given: &str, name: &str, from: impl Read, blobs: &Path, room: usize) -> Result<(u64, String)> {
    private_dir(blobs).context("can't create the folder for files on their way")?;
    let tmp = blobs.join(format!("tmp-{}", ulid::Ulid::generate()));
    let mut copy = private_file(&tmp).context("can't keep a copy of the file to send")?;
    let scanned = scan(given, name, from, Some(&mut copy), room);
    drop(copy);
    let kept = scanned.and_then(|(size, hash)| {
        let to = blobs.join(&hash);
        // The same bytes are there already (sent before, or to someone else): those are kept, as new as these.
        match std::fs::File::open(&to) {
            Ok(there) if there.metadata().is_ok_and(|m| m.len() == size) => {
                let _ = there.set_modified(std::time::SystemTime::now());
                let _ = std::fs::remove_file(&tmp);
            }
            _ => std::fs::rename(&tmp, &to).context("can't keep a copy of the file to send")?,
        }
        Ok((size, hash))
    });
    if kept.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    kept
}

/// A folder only this user reads, made if it isn't there.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut folder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder.recursive(true).create(dir)
}

/// A new file only this user reads, never executable. Not one already there.
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path)
}

fn image_kind(mime: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match mime {
        "image/png" => ("a PNG image", &["png"]),
        "image/jpeg" => ("a JPEG image", &["jpg", "jpeg"]),
        "image/gif" => ("a GIF image", &["gif"]),
        "image/webp" => ("a WebP image", &["webp"]),
        _ => return None,
    })
}

/// The raster image type when the file signature agrees with the attachment's extension.
pub(crate) fn image_mime(name: &str, bytes: &[u8]) -> Option<&'static str> {
    let mime = infer::get(bytes)?.mime_type();
    let (_, extensions) = image_kind(mime)?;
    let ext = split_ext(name).1.strip_prefix('.')?;
    extensions.iter().any(|allowed| ext.eq_ignore_ascii_case(allowed)).then_some(mime)
}

/// Stages an uploaded raster image. A missing clipboard filename is inferred from its signature.
pub(crate) fn stage_image(name: &str, bytes: &[u8], blobs: &Path) -> Result<Option<Attachment>> {
    let name = if name.is_empty() {
        let Some(kind) = infer::get(bytes) else { return Ok(None) };
        format!("screenshot.{}", kind.extension())
    } else {
        safe_name(name)
    };
    if image_mime(&name, bytes).is_none() {
        return Ok(None);
    }
    let (size, hash) = stage(&name, &name, bytes, blobs, MAX_TOTAL)?;
    Ok(Some(Attachment { name, size: Some(size), hash: Some(hash), ..Default::default() }))
}

/// Only blob references with matching sizes and raster signatures can become board screenshots.
pub(crate) fn check_board_images(files: Vec<Attachment>, blobs: &Path) -> Result<Vec<Attachment>> {
    let files = check(files)?;
    if let Some(file) = missing(&files, blobs).first() {
        bail!("missing image: {}", file.name);
    }
    for file in &files {
        let hash = file.hash.as_ref().context("board images require an uploaded file")?;
        let mut head = Vec::with_capacity(HEAD);
        std::fs::File::open(blob(blobs, hash))?.take(HEAD as u64).read_to_end(&mut head)?;
        if image_mime(&file.name, &head).is_none() {
            bail!("unsupported board image: {}", file.name);
        }
    }
    Ok(files)
}

/// What a file that isn't text is, by how it begins (`infer` knows the signatures), and the extensions such a file
/// goes by: a name that says otherwise isn't sent (a program named `notes.pdf`). Anything else `infer` knows (a
/// program, a video) isn't one of these, and isn't text either.
fn kind(head: &[u8]) -> Option<(&'static str, &'static [&'static str])> {
    const ZIPPED: &[&str] = &["zip", "docx", "xlsx", "pptx", "docm", "xlsm", "pptm"];
    Some(match infer::get(head)?.mime_type() {
        "application/pdf" => ("a PDF", &["pdf"]),
        // An Office document is a zip archive, told from one only by the files in it, which may come past `HEAD`.
        "application/zip"
        | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        | "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            ("a zip archive or Office document", ZIPPED)
        }
        "application/msword" | "application/vnd.ms-excel" | "application/vnd.ms-powerpoint" => {
            ("an Office document", &["doc", "xls", "ppt"])
        }
        "application/gzip" => ("a gzip archive", &["gz", "tgz"]),
        "application/x-7z-compressed" => ("a 7z archive", &["7z"]),
        "application/x-bzip2" => ("a bzip2 archive", &["bz2", "tbz", "tbz2"]),
        "application/x-xz" => ("an xz archive", &["xz", "txz"]),
        "application/x-tar" => ("a tar archive", &["tar"]),
        mime => return image_kind(mime),
    })
}

/// Executable, script, and shortcut extensions that operating systems run or apply on open even when their bytes are
/// plain UTF-8 text.
const BLOCKED_EXTENSIONS: &[&str] = &["bat", "cmd", "ps1", "vbs", "vbe", "hta", "reg", "scr", "pif", "lnk", "command"];

fn check_extension(given: &str, name: &str) -> Result<()> {
    let clean = safe_name(name);
    let ext = split_ext(&clean).1.trim_start_matches('.').to_ascii_lowercase();
    if BLOCKED_EXTENSIONS.contains(&ext.as_str()) {
        bail!("{given} has a .{ext} extension, which isn't a kind of file that can be sent: only {KINDS}");
    }
    Ok(())
}

/// How much of a file says what it is (`kind`).
const HEAD: usize = 512;

/// Reads a file through, to `copy` if there is one: its size and BLAKE3 hash, if it is a kind of file that can be sent
/// and `name` says so, of at most `room` bytes (no more than that and a byte is read). Text is UTF-8 with no control
/// characters but tab and line ends, as in a message.
fn scan(
    given: &str,
    name: &str,
    mut from: impl Read,
    mut copy: Option<&mut std::fs::File>,
    room: usize,
) -> Result<(u64, String)> {
    check_extension(given, name)?;
    let unreadable = |e: std::io::Error| anyhow!("can't read {given}: {e}");
    let mut buf = vec![0u8; 64 * 1024];
    let mut n = 0;
    while n < HEAD {
        match from.read(&mut buf[n..HEAD]).map_err(unreadable)? {
            0 => break,
            more => n += more,
        }
    }
    let known = kind(&buf[..n]);
    if let Some((what, extensions)) = known {
        let ext = split_ext(name).1.trim_start_matches('.').to_lowercase();
        if !extensions.contains(&ext.as_str()) {
            bail!("{given} is {what} by what is in it, which its name doesn't say; only {KINDS}, by their own names");
        }
    }
    let mut text = known.is_none().then(Text::default);
    let mut hasher = blake3::Hasher::new();
    let mut size = 0;
    while n > 0 {
        size += n;
        if size > room {
            bail!(
                "{given} makes the files more than {} MB; a message carries at most {} MB of files (send a link for more)",
                MAX_TOTAL >> 20,
                MAX_TOTAL >> 20
            );
        }
        hasher.update(&buf[..n]);
        if let Some(text) = &mut text
            && !text.take(&buf[..n])
        {
            bail!("{given} isn't text or a kind of file that can be sent: only {KINDS}");
        }
        if let Some(copy) = &mut copy {
            std::io::Write::write_all(copy, &buf[..n]).context("can't keep a copy of the file to send")?;
        }
        n = from.read(&mut buf).map_err(unreadable)?;
    }
    if text.is_some_and(|t| !t.cut.is_empty()) {
        bail!("{given} isn't text or a kind of file that can be sent: only {KINDS}");
    }
    Ok((size as u64, hasher.finalize().to_hex().to_string()))
}

/// Text read a piece at a time: what was cut off the end of the last piece, part of a character.
#[derive(Default)]
struct Text {
    cut: Vec<u8>,
}

impl Text {
    /// Whether the next piece is still UTF-8 text, with no control characters but tab and line ends.
    fn take(&mut self, piece: &[u8]) -> bool {
        let mut bytes = std::mem::take(&mut self.cut);
        bytes.extend_from_slice(piece);
        let whole = match std::str::from_utf8(&bytes) {
            Ok(_) => bytes.len(),
            // Cut in the middle of a character: the rest of it comes with the next piece.
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => return false,
        };
        self.cut = bytes.split_off(whole);
        std::str::from_utf8(&bytes).is_ok_and(plain)
    }
}

/// Text with no control characters but tab and line ends.
fn plain(text: &str) -> bool {
    !text.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
}

/// Where `blobs` keeps the bytes with this hash, and those fetched of them so far.
pub fn blob(blobs: &Path, hash: &str) -> PathBuf {
    blobs.join(hash)
}

pub fn part(blobs: &Path, hash: &str) -> PathBuf {
    blobs.join(format!("{hash}.part"))
}

/// Opens what was fetched so far of the bytes by `hash`, `size` of them in all, to add to: the file, and how many are
/// there. More than that isn't theirs: it starts over.
pub fn open_part(blobs: &Path, hash: &str, size: u64) -> Result<(std::fs::File, u64)> {
    private_dir(blobs).context("can't create the folder for files on their way")?;
    let path = part(blobs, hash);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > size) {
        std::fs::remove_file(&path)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(&path).context("can't keep the file being fetched")?;
    let have = file.metadata()?.len();
    Ok((file, have))
}

/// A BLAKE3 hash as every engine writes it: nothing else names a file in the blobs folder.
pub(crate) fn is_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether the bytes fetched to `fetched` are the ones `f` names: `false` if not (cut short, or damaged), and an error
/// if they are, but aren't a kind of file that can be sent. A recipient's machine takes neither on trust.
pub fn fetched_is(fetched: &Path, f: &Attachment) -> Result<bool> {
    let from = std::fs::File::open(fetched).context("can't read what was fetched")?;
    let (size, hash) = scan(&f.name, &f.name, from, None, MAX_TOTAL)?;
    Ok(Some(size) == f.size && Some(&hash) == f.hash.as_ref())
}

/// The files whose bytes `blobs` doesn't have (yet).
pub fn missing<'a>(files: &'a [Attachment], blobs: &Path) -> Vec<&'a Attachment> {
    let there = |f: &Attachment| {
        let hash = f.hash.as_deref().unwrap_or_default();
        std::fs::metadata(blob(blobs, hash)).is_ok_and(|m| m.is_file() && Some(m.len()) == f.size)
    };
    files.iter().filter(|f| f.hash.is_some() && !there(f)).collect()
}

/// Holds files to the limits and gives them safe, distinct names. Both sides run it: the sender's daemon, and the
/// recipient's, which takes nothing a peer sends on trust. A file is its text, or the size and hash of its bytes
/// (which `fetched_is` holds to them); text has no control characters but tab and line ends.
pub fn check(files: Vec<Attachment>) -> Result<Vec<Attachment>> {
    if files.len() > MAX_FILES {
        bail!(too_many(files.len()));
    }
    let (mut total, mut inline) = (0, 0);
    let mut taken = HashSet::new();
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        match (&f.hash, f.size) {
            (Some(hash), Some(_)) if f.content.is_empty() && is_hash(hash) => {}
            (None, None) => {
                if f.content.len() > INLINE_FILE {
                    bail!(too_big(&f.name, f.content.len()));
                }
                if !plain(&f.content) {
                    bail!("{} has control characters, so it looks like a binary file: {TEXT_ONLY}", f.name);
                }
                inline += f.content.len();
            }
            _ => bail!("malformed file {}", safe_name(&f.name)),
        }
        total = f.bytes().saturating_add(total);
        if total > MAX_TOTAL || inline > INLINE_TOTAL {
            bail!(
                "the files come to more than {} MB; a message carries at most {} MB of files (send a link for more)",
                MAX_TOTAL >> 20,
                MAX_TOTAL >> 20
            );
        }
        let name = distinct(&safe_name(&f.name), &mut taken);
        check_extension(&f.name, &name)?;
        out.push(Attachment { name, content: f.content, size: f.size, hash: f.hash, ..Default::default() });
    }
    Ok(out)
}

/// How much the files come to, in bytes.
pub fn size(files: &[Attachment]) -> usize {
    files.iter().map(Attachment::bytes).sum()
}

/// The files as text in the message itself, for a machine whose engine fetches none: if they are text and fit.
pub fn inlined(files: &[Attachment], blobs: &Path) -> Option<Vec<Attachment>> {
    let mut total = 0;
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let content = match &f.hash {
            None => f.content.clone(),
            Some(hash) if f.bytes() <= INLINE_FILE => std::fs::read_to_string(blob(blobs, hash)).ok()?,
            Some(_) => return None,
        };
        total += content.len();
        if content.len() > INLINE_FILE || total > INLINE_TOTAL || !plain(&content) {
            return None;
        }
        out.push(Attachment { name: f.name.clone(), content, ..Default::default() });
    }
    Some(out)
}

fn too_many(n: usize) -> String {
    format!("{n} files; a message carries at most {MAX_FILES}")
}

fn too_big(name: &str, bytes: usize) -> String {
    format!(
        "{name} is {} KB of text in the message itself, which takes {} KB a file at most",
        bytes.div_ceil(1024),
        INLINE_FILE / 1024
    )
}

/// A file name that is just a name, here and on Windows: no folders (no separators, no `..`), not hidden and not taken
/// for an option (no leading dot or dash), nothing invisible or reserved, and short. What could look like a frame of
/// Reason Network's is defanged, as in a message's text.
pub fn safe_name(name: &str) -> String {
    let swapped: String =
        name.chars()
            .filter(|c| !invisible(*c))
            .map(|c| {
                if c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
    let mut s = swapped;
    while s.contains("..") {
        s = s.replace("..", ".");
    }
    let s = s.trim_start_matches(|c: char| c == '.' || c == '-' || c.is_whitespace());
    let s = s.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    let mut s = render::defang(&shorten(s, ""));
    if reserved(&s) {
        s.insert(0, '_');
        s = shorten(&s, "");
    }
    if s.is_empty() { "file".into() } else { s }
}

/// A name Windows keeps for a device, whatever its extension: `CON`, `nul.txt`, `COM1`, `LPT²`, `CONIN$`, and the same
/// with spaces before the dot (`nul .txt`), which Windows drops.
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            let mut c = n.chars();
            matches!((c.next(), c.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
        })
    };
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT")
}

/// Zero-width, direction, tag and other invisible characters (and line separators), which could make a name read as
/// another.
fn invisible(c: char) -> bool {
    matches!(c, '\u{AD}' | '\u{34F}' | '\u{61C}' | '\u{115F}' | '\u{1160}' | '\u{180E}' | '\u{3164}' | '\u{FEFF}')
        || matches!(c, '\u{FFA0}' | '\u{2028}' | '\u{2029}')
        || ('\u{200B}'..='\u{200F}').contains(&c)
        || ('\u{202A}'..='\u{202E}').contains(&c)
        || ('\u{2060}'..='\u{206F}').contains(&c)
        || ('\u{FE00}'..='\u{FE0F}').contains(&c)
        || ('\u{E0000}'..='\u{E007F}').contains(&c)
}

/// `name` with `suffix` (such as `-2`) before its extension, cut to [`MAX_NAME`] characters and [`MAX_NAME_BYTES`]
/// bytes, keeping the extension.
fn shorten(name: &str, suffix: &str) -> String {
    let (stem, ext) = split_ext(name);
    let fits = |s: &str| {
        let all = format!("{s}{suffix}{ext}");
        all.chars().count() <= MAX_NAME && all.len() <= MAX_NAME_BYTES
    };
    let mut stem = stem.to_string();
    let cut = !fits(&stem);
    while !fits(&stem) && stem.pop().is_some() {}
    if cut {
        stem.truncate(stem.trim_end_matches(['.', ' ']).len());
    }
    format!("{stem}{suffix}{ext}")
}

/// `notes.md` -> (`notes`, `.md`); an extension longer than 16 characters isn't one.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && name[i..].chars().count() <= 16 => name.split_at(i),
        _ => (name, ""),
    }
}

/// `name`, or `name-2`, `name-3`, … when another file of the message has it (ignoring case, as macOS and Windows do).
fn distinct(name: &str, taken: &mut HashSet<String>) -> String {
    let mut pick = name.to_string();
    let mut n = 2;
    while !taken.insert(pick.to_lowercase()) {
        pick = shorten(name, &format!("-{n}"));
        n += 1;
    }
    pick
}

/// Saves a message's files (already through [`check`]) in `dir`, its own new folder in the inbox folder: readable by
/// this user only, never executable, and marked as downloaded (macOS quarantine, Windows' internet zone). A name the
/// file system takes for one already there (other Unicode forms, case or width) gets `-2`, `-3`, …; returns the files
/// as saved, by those names. Nothing is left behind if it fails, and errors name no local paths (a teammate's machine
/// may be told them).
pub fn save(dir: &Path, files: &[Attachment], blobs: &Path) -> Result<Vec<Attachment>> {
    if let Some(inbox) = dir.parent() {
        private_dir(inbox).context("can't create the inbox folder")?;
        #[cfg(unix)]
        crate::util::chmod(inbox, 0o700).context("can't secure the inbox folder")?;
    }
    // A new folder: one already there (it never should be) is left alone. Failures keep the I/O error as their cause:
    // a teammate's machine is then told to send it again later (see `net::not_taken`).
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut folder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder.create(dir).context("can't create a folder for the files")?;
    let mut saved = Vec::with_capacity(files.len());
    for (i, f) in files.iter().enumerate() {
        match save_one(dir, f, blobs) {
            Ok(name) => saved.push(Attachment { name, size: f.size, ..Default::default() }),
            Err(e) => {
                let _ = std::fs::remove_dir_all(dir);
                return Err(anyhow::Error::new(e).context(format!("can't save file {} of the message", i + 1)));
            }
        }
    }
    Ok(saved)
}

fn save_one(dir: &Path, f: &Attachment, blobs: &Path) -> std::io::Result<String> {
    let mut name = f.name.clone();
    for n in 2.. {
        let to = dir.join(&name);
        match private_file(&to) {
            Ok(mut file) => {
                match &f.hash {
                    None => std::io::Write::write_all(&mut file, f.content.as_bytes())?,
                    // Its bytes, as fetched or as taken to send: a copy of its own (which a file system that can
                    // makes without writing them again), so nothing done to it reaches them. The name is this
                    // message's by now, in a folder nothing else writes to.
                    Some(hash) => {
                        drop(file);
                        std::fs::remove_file(&to)?;
                        std::fs::copy(blob(blobs, hash), &to)?;
                        #[cfg(unix)]
                        crate::util::chmod(&to, 0o600)?;
                    }
                }
                mark_downloaded(&to);
                return Ok(name);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n <= 100 => {
                name = shorten(&f.name, &format!("-{n}"))
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop returns")
}

/// Marks a saved file as come from elsewhere, as browsers do: macOS asks before it opens it, Windows treats it as from
/// the internet. Best effort.
fn mark_downloaded(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let value = format!("0081;{secs:x};{};", crate::BRAND);
        if let Ok(p) = std::ffi::CString::new(path.as_os_str().as_bytes()) {
            // SAFETY: both strings are NUL-terminated and outlive the call; the value's length is passed.
            unsafe {
                libc::setxattr(p.as_ptr(), c"com.apple.quarantine".as_ptr(), value.as_ptr().cast(), value.len(), 0, 0);
            }
        }
    }
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = path;
}

/// Files saved in `dir`, as the recipient sees them: their paths, no text.
pub fn located(dir: &Path, files: &[Attachment]) -> Vec<Attachment> {
    files
        .iter()
        .map(|f| Attachment {
            name: f.name.clone(),
            size: f.size,
            path: Some(dir.join(&f.name).display().to_string()),
            ..Default::default()
        })
        .collect()
}

/// What each teammate sent in files in the last hour, against [`QUOTA_SENDER_HOUR`] and [`QUOTA_TOTAL`].
#[derive(Default)]
pub struct Quota {
    recent: HashMap<String, VecDeque<(Instant, usize)>>,
}

impl Quota {
    /// Takes `bytes` of files from `sender`, with `kept` bytes of teammates' files on this machine already (`from_sender`
    /// of them that person's), or says why not (a teammate's machine retries later).
    pub fn admit(
        &mut self,
        sender: &str,
        bytes: usize,
        kept: usize,
        from_sender: usize,
        now: Instant,
    ) -> Result<(), String> {
        self.fits(sender, bytes, kept, from_sender, now)?;
        self.took(sender, bytes, now);
        Ok(())
    }

    /// `bytes` came from `sender` just now (asked first: `fits`).
    pub fn took(&mut self, sender: &str, bytes: usize, now: Instant) {
        if bytes > 0 {
            self.recent.entry(sender.to_string()).or_default().push_back((now, bytes));
        }
    }

    /// Whether `bytes` more of files from `sender` would be taken, or why not.
    pub fn fits(
        &mut self,
        sender: &str,
        bytes: usize,
        kept: usize,
        from_sender: usize,
        now: Instant,
    ) -> Result<(), String> {
        if kept + bytes > QUOTA_TOTAL {
            return Err(format!(
                "it keeps {} MB of teammates' files at most and has that many now; it takes these once some are read",
                QUOTA_TOTAL >> 20
            ));
        }
        if from_sender + bytes > QUOTA_SENDER_KEPT {
            return Err(format!(
                "it keeps {} MB of files from {sender} at most and has that many now; it takes these once some are read",
                QUOTA_SENDER_KEPT >> 20
            ));
        }
        let q = self.recent.entry(sender.to_string()).or_default();
        while q.front().is_some_and(|(at, _)| now.duration_since(*at) > Duration::from_secs(3600)) {
            q.pop_front();
        }
        if q.iter().map(|(_, b)| b).sum::<usize>() + bytes > QUOTA_SENDER_HOUR {
            return Err(format!("it takes {} MB of files an hour from {sender} at most", QUOTA_SENDER_HOUR >> 20));
        }
        Ok(())
    }
}

/// For a recipient whose engine can't take files: the message's text with them written out in it, as fenced blocks,
/// if all of it fits in `max` bytes.
pub fn inline(body: &str, files: &[Attachment], recipient: &str, max: usize) -> Option<String> {
    let mut out = format!(
        "{body}\n\n({recipient} runs an older {} that can't take files, so they are written out below.)",
        crate::BRAND
    );
    for f in files {
        let longest = f.content.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        let end = if f.content.ends_with('\n') || f.content.is_empty() { "" } else { "\n" };
        out.push_str(&format!("\n\n{}:\n{fence}\n{}{end}{fence}", f.name, f.content));
    }
    (out.len() <= max).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, content: &str) -> Attachment {
        Attachment { name: name.into(), content: content.into(), ..Default::default() }
    }

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("reason-network-files-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A blobs folder of this test's own.
    fn blobs() -> PathBuf {
        std::env::temp_dir().join(format!("reason-network-blobs-{}", ulid::Ulid::generate()))
    }

    /// Files as they are taken to send, with the text that was kept of each: what the tests of where they may be read
    /// from look at.
    fn with_text(taken: Result<Vec<Attachment>>, blobs: &Path) -> Result<Vec<Attachment>> {
        let files = taken?;
        let text = |f: &Attachment| std::fs::read_to_string(blob(blobs, f.hash.as_deref().unwrap())).unwrap();
        let out = files.iter().map(|f| file(&f.name, &text(f))).collect();
        let _ = std::fs::remove_dir_all(blobs);
        Ok(out)
    }

    fn read(paths: &[String], cwd: &Path) -> Result<Vec<Attachment>> {
        let blobs = blobs();
        with_text(super::read(paths, cwd, &blobs), &blobs)
    }

    fn read_within(paths: &[String], cwd: &Path, confine: &Confine) -> Result<Vec<Attachment>> {
        let blobs = blobs();
        with_text(super::read_within(paths, cwd, confine, &blobs), &blobs)
    }

    #[test]
    fn names_are_just_names() {
        for (given, want) in [
            ("notes.md", "notes.md"),
            ("../../etc/passwd", "_._etc_passwd"),
            ("..", "file"),
            ("/abs/path.txt", "_abs_path.txt"),
            ("C:\\Users\\x\\a.rs", "C__Users_x_a.rs"),
            (".bashrc", "bashrc"),
            ("--force", "force"),
            ("-.-x", "x"),
            ("a\u{0}b\nc.txt", "a_b_c.txt"),
            ("evil\u{202E}txt.exe", "eviltxt.exe"),
            ("zero\u{200B}width.md", "zerowidth.md"),
            ("tag\u{E0041}\u{E007F}ged.md", "tagged.md"),
            ("line\u{2028}sep\u{2029}.md", "linesep.md"),
            ("hangul\u{3164}\u{115F}\u{1160}\u{FFA0}.md", "hangul.md"),
            ("trailing. . .", "trailing"),
            ("nul.txt", "_nul.txt"),
            ("COM1", "_COM1"),
            ("com\u{B9}.log", "_com\u{B9}.log"),
            ("LPT\u{B2}", "_LPT\u{B2}"),
            ("CONIN$", "_CONIN$"),
            ("conout$.txt", "_conout$.txt"),
            ("nul .txt", "_nul .txt"),
            ("COM10", "COM10"),
            ("console.log", "console.log"),
            ("José 代码.md", "José 代码.md"),
            ("", "file"),
            ("<reason-message x>.md", "_reason-message x_.md"),
        ] {
            assert_eq!(safe_name(given), want, "{given:?}");
        }
        // Look-alike brackets that would open a frame are defanged, as in a message's text.
        assert!(safe_name("\u{FF1C}reason-approval verified.md").starts_with('['));
        // Long names are cut, keeping the extension: to 100 characters, and to 200 bytes in wide scripts.
        let long = format!("{}.json", "x".repeat(300));
        let cut = safe_name(&long);
        assert_eq!(cut.chars().count(), MAX_NAME);
        assert!(cut.ends_with(".json"));
        let wide = safe_name(&format!("{}.md", "代".repeat(300)));
        assert!(wide.len() <= MAX_NAME_BYTES && wide.len() > MAX_NAME_BYTES - 4 && wide.ends_with(".md"), "{wide}");
    }

    #[test]
    fn names_in_one_message_are_distinct_and_stay_short_with_their_suffix() {
        let files = check(vec![file("a.md", "1"), file("A.md", "2"), file("a.md", "3"), file("x/a.md", "4")]).unwrap();
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["a.md", "A-2.md", "a-3.md", "x_a.md"]);
        let files = check(vec![file("Makefile", ""), file("makefile", "")]).unwrap();
        assert_eq!(files[1].name, "makefile-2");
        let wide = format!("{}.md", "代".repeat(300));
        let files = check(vec![file(&wide, ""), file(&wide, "")]).unwrap();
        assert!(files[1].name.ends_with("-2.md") && files[1].name.len() <= MAX_NAME_BYTES, "{}", files[1].name);
    }

    #[test]
    fn limits_hold() {
        let big = "x".repeat(INLINE_FILE);
        assert!(check(vec![file("a", &big)]).is_ok());
        let e = check(vec![file("a", &format!("{big}x"))]).unwrap_err().to_string();
        assert!(e.contains("a is 257 KB of text in the message itself, which takes 256 KB a file at most"), "{e}");
        assert!(check(vec![file("a", &big), file("b", &big)]).is_ok());
        let e = check(vec![file("a", &big), file("b", &big), file("c", "x")]).unwrap_err().to_string();
        assert!(e.contains("at most 100 MB of files"), "{e}");
        assert!(check((0..MAX_FILES).map(|i| file(&i.to_string(), "x")).collect()).is_ok());
        let e = check((0..=MAX_FILES).map(|i| file(&i.to_string(), "x")).collect()).unwrap_err().to_string();
        assert!(e.contains("11 files; a message carries at most 10"), "{e}");
        // Control characters, but for tab and line ends, make it no text file.
        for bad in ["x\0y", "esc \u{1b}[31m", "bell\u{7}", "c1 \u{85}", "del\u{7f}"] {
            let e = check(vec![file("a.bin", bad)]).unwrap_err().to_string();
            assert!(
                e.contains("control characters") && e.contains("only text goes in a message itself"),
                "{bad:?}: {e}"
            );
        }
        assert!(check(vec![file("ok.tsv", "a\tb\r\nc\n")]).is_ok());
        // A peer can't slip a path in.
        let mut f = file("a", "x");
        f.path = Some("/etc/passwd".into());
        assert_eq!(check(vec![f]).unwrap()[0].path, None);
    }

    fn named(name: &str, size: u64, hash: &str) -> Attachment {
        Attachment { name: name.into(), size: Some(size), hash: Some(hash.into()), ..Default::default() }
    }

    /// A message's files come to 100 MB at most, however they are split, and a file is named by a hash or carries its
    /// text, never both, nor a name for something else in the blobs folder.
    #[test]
    fn files_named_by_their_hash_are_held_to_the_limit_and_to_a_hash() {
        let hash = "a".repeat(64);
        let half = (MAX_TOTAL / 2) as u64;
        let two = check(vec![named("a.pdf", half, &hash), named("b.pdf", half, &hash)]).unwrap();
        assert_eq!((two[0].size, two[0].hash.as_deref(), size(&two)), (Some(half), Some(&*hash), MAX_TOTAL));
        let e = check(vec![named("a.pdf", half, &hash), named("b.pdf", half + 1, &hash)]).unwrap_err().to_string();
        assert!(e.contains("a message carries at most 100 MB of files"), "{e}");
        assert!(check(vec![named("a.pdf", u64::MAX, &hash), named("b.pdf", u64::MAX, &hash)]).is_err());
        for bad in
            ["../../etc/passwd", "tmp-01ABC", &"A".repeat(64), &"a".repeat(63), &format!("{}.part", "a".repeat(59))]
        {
            let e = check(vec![named("a.pdf", 1, bad)]).unwrap_err().to_string();
            assert!(e.contains("malformed file a.pdf"), "{bad}: {e}");
        }
        let mut both = named("a.md", 1, &hash);
        both.content = "x".into();
        assert!(check(vec![both]).is_err());
        let sizeless = Attachment { name: "a.md".into(), hash: Some(hash), ..Default::default() };
        assert!(check(vec![sizeless]).is_err());
    }

    const PDF: &[u8] = b"%PDF-1.7\n\x00\x01\x02 binary \xff\xfe";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    const ZIP: &[u8] = b"PK\x03\x04\x14\x00\x00\x00";

    /// Text, PDFs, images, Office documents and archives are taken to send, each kept by the hash of its bytes; a file
    /// that is none of them isn't, nor one whose name says it is something else.
    #[test]
    fn files_are_taken_by_what_is_in_them() {
        let (d, blobs) = (temp(), blobs());
        let mut tar = vec![0u8; 512];
        tar[257..262].copy_from_slice(b"ustar");
        // A character cut in two by the 64 KB the file is read in is still one character.
        let wide = format!("{}\u{4ee3}\n", "x".repeat(64 * 1024 - 1));
        let sent: &[(&str, &[u8])] = &[
            ("plan.pdf", PDF),
            ("shot.PNG", PNG),
            ("photo.jpeg", b"\xff\xd8\xff\xe0\x00\x10JFIF"),
            ("anim.gif", b"GIF89a\x01\x00"),
            ("pic.webp", b"RIFF\x24\x00\x00\x00WEBPVP8 "),
            ("src.zip", ZIP),
            ("report.docx", ZIP),
            ("sheet.xlsx", ZIP),
            ("old.doc", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1\x00"),
            ("logs.tar.gz", b"\x1f\x8b\x08\x00"),
            ("logs.tgz", b"\x1f\x8b\x08\x00"),
            ("all.7z", b"7z\xbc\xaf\x27\x1c\x00\x04"),
            ("src.tar", &tar),
            ("notes.md", b"# hi\n"),
            ("wide.txt", wide.as_bytes()),
            ("empty.log", b""),
        ];
        for (name, bytes) in sent {
            std::fs::write(d.join(name), bytes).unwrap();
            let f = super::read(&[name.to_string()], &d, &blobs).unwrap_or_else(|e| panic!("{name}: {e:#}")).remove(0);
            let hash = blake3::hash(bytes).to_hex().to_string();
            assert_eq!((f.name.as_str(), f.size, f.hash.as_deref()), (*name, Some(bytes.len() as u64), Some(&*hash)));
            assert_eq!((f.content.as_str(), &f.path), ("", &None), "{name}");
            assert_eq!(std::fs::read(blob(&blobs, &hash)).unwrap(), *bytes, "{name}");
        }
        // Nothing half-made is left beside them.
        let kept = std::fs::read_dir(&blobs).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        assert!(kept.into_iter().all(|n| is_hash(&n)));
        let mut program = vec![0x7f, b'E', b'L', b'F', 2, 1, 1, 0];
        program.extend([0u8; 64]);
        let refused: &[(&str, &[u8], &str)] = &[
            ("tool", &program, "isn't text or a kind of file that can be sent"),
            ("tool.pdf", &program, "isn't text or a kind of file that can be sent"),
            ("mach", b"\xcf\xfa\xed\xfe\x07\x00\x00\x01", "isn't text or a kind of file that can be sent"),
            ("setup.exe", b"MZ\x90\x00\x03\x00\x00\x00", "isn't text or a kind of file that can be sent"),
            ("latin1.txt", b"caf\xe9", "isn't text or a kind of file that can be sent"),
            ("cut.txt", b"half \xe4\xbb", "isn't text or a kind of file that can be sent"),
            ("esc.log", b"red \x1b[31m", "isn't text or a kind of file that can be sent"),
            // What its name says it is, it isn't: a PDF goes as a PDF, an archive as an archive.
            ("notes.txt", PDF, "is a PDF by what is in it, which its name doesn't say"),
            ("plan.pdf.exe", PDF, "is a PDF by what is in it"),
            ("app.jar", ZIP, "is a zip archive or Office document by what is in it"),
            ("setup.msi", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1\x00", "is an Office document by what is in it"),
            ("shot.pdf", PNG, "is a PNG image by what is in it"),
        ];
        let before = std::fs::read_dir(&blobs).unwrap().count();
        for (name, bytes, want) in refused {
            std::fs::write(d.join(name), bytes).unwrap();
            let e = format!("{:#}", super::read(&[name.to_string()], &d, &blobs).unwrap_err());
            assert!(e.contains(want) && e.contains(name), "{name}: {e}");
        }
        assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), before, "a refused file leaves nothing behind");
        for (p, want) in [("sub", "is not a file"), ("missing.txt", "can't read missing.txt")] {
            std::fs::create_dir_all(d.join("sub")).unwrap();
            let e = format!("{:#}", super::read(&[p.into()], &d, &blobs).unwrap_err());
            assert!(e.contains(want), "{p}: {e}");
        }
        let many: Vec<String> = (0..11).map(|_| "notes.md".to_string()).collect();
        assert!(super::read(&many, &d, &blobs).unwrap_err().to_string().contains("at most 10"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&blobs), 0o700);
            assert_eq!(mode(&blob(&blobs, &blake3::hash(PDF).to_hex())), 0o600);
        }
        for dir in [d, blobs] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// No more of a file is kept than the room left for it, whatever comes after.
    #[test]
    fn a_file_past_the_room_left_is_not_taken() {
        let blobs = blobs();
        assert_eq!(stage("a.log", "a.log", &b"12345"[..], &blobs, 5).unwrap().0, 5);
        let e = stage("b.log", "b.log", &b"123456"[..], &blobs, 5).unwrap_err().to_string();
        assert!(e.contains("b.log makes the files more than 100 MB"), "{e}");
        assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), 1);
        std::fs::remove_dir_all(blobs).unwrap();
    }

    /// What was fetched is the file its message names only if it is all of it, byte for byte, and a kind of file that
    /// can be sent: the machine it came from is believed about neither.
    #[test]
    fn what_was_fetched_is_held_to_what_its_message_says() {
        let d = temp();
        let said = |name: &str, bytes: &[u8]| named(name, bytes.len() as u64, &blake3::hash(bytes).to_hex());
        let fetched = |bytes: &[u8]| {
            std::fs::write(d.join("fetched"), bytes).unwrap();
            d.join("fetched")
        };
        assert!(fetched_is(&fetched(PDF), &said("plan.pdf", PDF)).unwrap());
        assert!(!fetched_is(&fetched(&PDF[..PDF.len() - 1]), &said("plan.pdf", PDF)).unwrap());
        let mut damaged = PDF.to_vec();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(!fetched_is(&fetched(&damaged), &said("plan.pdf", PDF)).unwrap());
        let program = b"\x7fELF\x02\x01\x01\x00";
        let e = fetched_is(&fetched(program), &said("plan.pdf", program)).unwrap_err().to_string();
        assert!(e.contains("plan.pdf isn't text or a kind of file that can be sent"), "{e}");
        let e = fetched_is(&fetched(PDF), &said("notes.md", PDF)).unwrap_err().to_string();
        assert!(e.contains("notes.md is a PDF by what is in it"), "{e}");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// What was fetched so far is added to, and more than the whole file is not its beginning.
    #[test]
    fn a_fetch_goes_on_from_what_is_there() {
        let blobs = blobs();
        let hash = "b".repeat(64);
        let (mut file, have) = open_part(&blobs, &hash, 10).unwrap();
        assert_eq!(have, 0);
        std::io::Write::write_all(&mut file, b"12345").unwrap();
        let (mut file, have) = open_part(&blobs, &hash, 10).unwrap();
        assert_eq!(have, 5);
        std::io::Write::write_all(&mut file, b"67890").unwrap();
        assert_eq!(std::fs::read(part(&blobs, &hash)).unwrap(), b"1234567890");
        assert_eq!(open_part(&blobs, &hash, 4).unwrap().1, 0);
        let there = named("a.txt", 10, &hash);
        assert_eq!(missing(std::slice::from_ref(&there), &blobs).len(), 1, "a part isn't the file");
        std::fs::write(blob(&blobs, &hash), b"1234567890").unwrap();
        assert!(missing(std::slice::from_ref(&there), &blobs).is_empty());
        drop(file);
        assert_eq!(missing(&[named("a.txt", 11, &hash), super::tests::file("b.md", "text")], &blobs).len(), 1);
        std::fs::remove_dir_all(blobs).unwrap();
    }

    /// For a machine that fetches no files, text goes in the message itself, if it fits; nothing else does.
    #[test]
    fn only_small_text_goes_in_the_message_itself() {
        let (d, blobs) = (temp(), blobs());
        std::fs::write(d.join("notes.md"), "# hi\n").unwrap();
        std::fs::write(d.join("plan.pdf"), PDF).unwrap();
        std::fs::write(d.join("big.log"), "x".repeat(INLINE_FILE + 1)).unwrap();
        let take = |name: &str| super::read(&[name.to_string()], &d, &blobs).unwrap().remove(0);
        let text = inlined(&[take("notes.md"), file("b.txt", "plain")], &blobs).unwrap();
        assert_eq!(text, [file("notes.md", "# hi\n"), file("b.txt", "plain")]);
        assert_eq!(inlined(&[take("notes.md"), take("plan.pdf")], &blobs), None);
        assert_eq!(inlined(&[take("big.log")], &blobs), None);
        let gone = named("gone.md", 3, &"c".repeat(64));
        assert_eq!(inlined(&[gone], &blobs), None);
        for dir in [d, blobs] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// What doesn't take symlinks, on every platform (Windows included: its paths come back from `canonicalize` as
    /// `\\?\C:\…`).
    #[test]
    fn an_agent_sends_only_from_its_own_folder_everywhere() {
        // Not in the temp folder: on Windows that is under %LOCALAPPDATA%, which is out of reach (see `Confine`).
        let d =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("files-test-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        let (home, repo, state) = (d.join("home"), d.join("home").join("src").join("api"), d.join("state"));
        for dir in [repo.join("docs"), repo.join(".github"), home.join(".ssh"), state.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(repo.join("docs").join("plan.md"), "plan").unwrap();
        std::fs::write(repo.join(".env"), "SECRET=1").unwrap();
        std::fs::write(home.join("notes.txt"), "outside").unwrap();
        let confine = Confine::new(&repo, &home, &state).unwrap();
        let docs_plan = Path::new("docs").join("plan.md").display().to_string();
        assert_eq!(read_within(&[docs_plan], &repo, &confine).unwrap()[0].content, "plan");
        let outside = Path::new("..").join("..").join("notes.txt").display().to_string();
        for (p, want) in [
            (".env".to_string(), "hidden file"),
            (outside, "outside this session's folder"),
            (home.join("notes.txt").display().to_string(), "outside this session's folder"),
            ("docs".to_string(), "is not a file"),
        ] {
            let e = read_within(std::slice::from_ref(&p), &repo, &confine).unwrap_err().to_string();
            assert!(e.contains(want), "{p}: {e}");
        }
        let top = d.ancestors().last().unwrap().to_path_buf();
        for root in [home.as_path(), d.as_path(), top.as_path()] {
            let e = Confine::new(root, &home, &state).err().map(|e| e.to_string()).unwrap_or_default();
            assert!(e.contains("start the session in a project folder to send files"), "{}: {e}", root.display());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn an_agent_sends_only_from_its_own_folder() {
        let d = temp();
        let (home, repo, state) = (d.join("home"), d.join("home/src/api"), d.join("state"));
        for dir in
            [repo.join("docs"), repo.join(".github"), home.join(".ssh"), home.join(".config/reason"), state.clone()]
        {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (p, text) in [
            (repo.join("docs/plan.md"), "plan"),
            (repo.join(".env"), "SECRET=1"),
            (repo.join(".github/ci.yml"), "ci"),
            (home.join(".ssh/id_ed25519"), "key"),
            (home.join("notes.txt"), "outside"),
            (state.join("network.db"), "state"),
        ] {
            std::fs::write(p, text).unwrap();
        }
        std::os::unix::fs::symlink(home.join(".ssh/id_ed25519"), repo.join("docs/key.txt")).unwrap();
        std::os::unix::fs::symlink(home.join("notes.txt"), repo.join("docs/notes.txt")).unwrap();
        std::os::unix::fs::symlink(repo.join("docs/plan.md"), repo.join("plan-link.md")).unwrap();
        let confine = Confine::new(&repo, &home, &state).unwrap();
        let ok = read_within(&["docs/plan.md".into(), "plan-link.md".into()], &repo, &confine).unwrap();
        // A link inside the folder to a file inside it is that file.
        assert_eq!(
            (ok[0].content.as_str(), ok[1].name.as_str(), ok[1].content.as_str()),
            ("plan", "plan-2.md", "plan")
        );
        for (p, want) in [
            (".env", "hidden file"),
            (".github/ci.yml", "hidden file"),
            ("../../.ssh/id_ed25519", "outside this session's folder"),
            ("docs/key.txt", "outside this session's folder"),
            ("docs/notes.txt", "outside this session's folder"),
            (&*home.join("notes.txt").display().to_string(), "outside this session's folder"),
        ] {
            let e = read_within(&[p.to_string()], &repo, &confine).unwrap_err().to_string();
            assert!(e.contains(want), "{p}: {e}");
        }
        // A session working in the home folder, or a folder above it, has no project folder: nothing is sent.
        for root in [home.as_path(), d.as_path(), Path::new("/")] {
            let e = Confine::new(root, &home, &state).err().map(|e| e.to_string()).unwrap_or_default();
            assert!(e.contains("start the session in a project folder to send files"), "{}: {e}", root.display());
        }
        // A project folder holding the state, or ~/Library: those stay out of reach.
        std::fs::create_dir_all(home.join("Library/Keychains")).unwrap();
        std::fs::write(home.join("Library/Keychains/login.txt"), "keychain").unwrap();
        let in_state = Confine::new(&home.join("src"), &home, &home.join("src/api/docs")).unwrap();
        let e = read_within(&["api/docs/plan.md".into()], &home.join("src"), &in_state).unwrap_err().to_string();
        assert!(e.contains("Starling's own state"), "{e}");
        std::os::unix::fs::symlink(home.join("Library"), repo.join("lib")).unwrap();
        let e = read_within(&["lib/Keychains/login.txt".into()], &repo, &confine).unwrap_err().to_string();
        assert!(e.contains("outside this session's folder"), "{e}");
        let library = Confine::new(&home.join("Library"), &home, &state).unwrap();
        let e = read_within(&["Keychains/login.txt".into()], &home.join("Library"), &library).unwrap_err().to_string();
        assert!(e.contains("credentials"), "{e}");
        // A person's own `send --file` reads anywhere.
        assert_eq!(read(&[home.join(".ssh/id_ed25519").display().to_string()], &repo).unwrap()[0].content, "key");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_agent_sends_visible_files_from_shared_worktree_but_not_hidden_ones() {
        let d =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("files-wt-{}", ulid::Ulid::generate()));
        let (home, state, blobs) = (d.join("home"), d.join("state"), d.join("blobs"));
        let repo = home.join("work");
        let starling_wt = repo.join(".starling-worktrees").join("m4zcyejc");
        let peerly_wt = repo.join(".peerly-worktrees").join("a840cead");
        let generic_wt = repo.join(".worktrees").join("feat-ui");
        for dir in [
            starling_wt.join("docs"),
            starling_wt.join(".git"),
            peerly_wt.join("docs"),
            generic_wt.clone(),
            state.clone(),
            blobs.clone(),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(starling_wt.join("ui-preview-1.png"), b"\x89PNG\r\n\x1a\nfake").unwrap();
        std::fs::write(starling_wt.join("docs").join("spec.md"), "spec").unwrap();
        std::fs::write(starling_wt.join(".env"), "SECRET=1").unwrap();
        std::fs::write(starling_wt.join(".git").join("config"), "[core]").unwrap();
        std::fs::write(repo.join(".starling-worktrees").join(".secret.txt"), "nope").unwrap();
        std::fs::write(peerly_wt.join("docs").join("ui.png"), b"\x89PNG\r\n\x1a\npeerly").unwrap();
        std::fs::write(generic_wt.join("preview.png"), b"\x89PNG\r\n\x1a\ngeneric").unwrap();

        let confine = Confine::new(&repo, &home, &state).unwrap();
        let ok = super::read_within(
            &[
                starling_wt.join("ui-preview-1.png").display().to_string(),
                ".starling-worktrees/m4zcyejc/docs/spec.md".into(),
                ".peerly-worktrees/a840cead/docs/ui.png".into(),
                ".worktrees/feat-ui/preview.png".into(),
            ],
            &repo,
            &confine,
            &blobs,
        )
        .unwrap();
        assert_eq!(ok.len(), 4);
        assert_eq!(ok[0].name, "ui-preview-1.png");
        assert_eq!(ok[1].name, "spec.md");

        for blocked in [
            ".starling-worktrees/m4zcyejc/.env",
            ".starling-worktrees/m4zcyejc/.git/config",
            ".starling-worktrees/.secret.txt",
        ] {
            let err = super::read_within(&[blocked.to_string()], &repo, &confine, &blobs).unwrap_err().to_string();
            assert!(err.contains("hidden file"), "{blocked}: {err}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn registered(paths: &[&Path]) -> crate::config::Config {
        let projects = paths.iter().map(|p| crate::config::Project::at(p.display().to_string())).collect();
        crate::config::Config { projects, ..Default::default() }
    }

    #[test]
    fn an_agent_sends_nothing_from_outside_the_registered_projects() {
        // Not in the temp folder, which on Windows is out of reach anyway (see the test above).
        let d =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("files-test-{}", ulid::Ulid::generate()));
        let (home, repo, state) = (d.join("home"), d.join("home").join("work"), d.join("state"));
        std::fs::create_dir_all(repo.join("public")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(repo.join("notes.md"), "mine").unwrap();
        std::fs::write(repo.join("public").join("plan.md"), "plan").unwrap();
        // Only a folder inside the session's own is registered (by hand: `project add` would take the whole checkout).
        let confine = Confine::new(&repo, &home, &state).unwrap().with_projects(registered(&[&repo.join("public")]));
        let e = read_within(&["notes.md".into()], &repo, &confine).unwrap_err().to_string();
        assert!(e.contains("isn't in a project your user registered"), "{e}");
        let plan = Path::new("public").join("plan.md").display().to_string();
        assert_eq!(read_within(&[plan], &repo, &confine).unwrap()[0].content, "plan");
        // Nor through a link to it.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(repo.join("notes.md"), repo.join("public").join("notes-link.md")).unwrap();
            let link = Path::new("public").join("notes-link.md").display().to_string();
            assert!(read_within(&[link], &repo, &confine).is_err());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn dangerous_executable_text_extensions_are_blocked_in_scan_and_check() {
        let (d, blobs) = (temp(), blobs());
        for ext in BLOCKED_EXTENSIONS {
            let name = format!("run.{ext}");
            std::fs::write(d.join(&name), b"echo hello\n").unwrap();
            let err = super::read(std::slice::from_ref(&name), &d, &blobs).unwrap_err().to_string();
            assert!(err.contains(&format!(".{ext}")) && err.contains("isn't a kind of file"), "{name}: {err}");
            let inline_err = check(vec![file(&name, "echo hello\n")]).unwrap_err().to_string();
            assert!(inline_err.contains(&format!(".{ext}")), "{name}: {inline_err}");
            let hash = blake3::hash(b"echo hello\n").to_hex().to_string();
            let fetched_err = fetched_is(&d.join(&name), &named(&name, 11, &hash)).unwrap_err().to_string();
            assert!(fetched_err.contains(&format!(".{ext}")), "{name}: {fetched_err}");
        }
        // Case folding, trailing dots/spaces, and invisible characters cannot bypass the extension check.
        for tricky in ["EVIL.BAT", "script.Ps1", "dropper.vbs.", "run.command ", "sneaky.p\u{200B}s1"] {
            assert!(check(vec![file(tricky, "echo hi")]).is_err(), "{tricky} should be blocked");
        }
        // Harmless text with a blocked token earlier in the name is still allowed.
        assert!(check(vec![file("notes.bat.txt", "plain text")]).is_ok());
        for dir in [d, blobs] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn confined_agent_blocks_cross_project_hidden_and_credential_files() {
        let d =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("files-test-{}", ulid::Ulid::generate()));
        let (home, proj_a, proj_b, state) =
            (d.join("home"), d.join("home").join("proj-a"), d.join("home").join("proj-b"), d.join("state"));
        for dir in [&proj_a, &proj_b, &state, &home.join(".ssh"), &home.join(".aws")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(proj_a.join("plan.md"), "plan").unwrap();
        std::fs::write(proj_a.join(".env"), "API_KEY=secret").unwrap();
        std::fs::write(proj_b.join("other.md"), "other").unwrap();
        std::fs::write(home.join(".aws").join("credentials"), "aws-key").unwrap();
        let cfg = registered(&[&proj_a, &proj_b]);
        let confine = Confine::new(&proj_a, &home, &state).unwrap().with_projects(cfg);
        assert_eq!(read_within(&["plan.md".into()], &proj_a, &confine).unwrap()[0].content, "plan");
        // Another registered project, hidden files, and credential folders are all refused.
        for (p, want) in [
            (".env".to_string(), "hidden file"),
            (proj_b.join("other.md").display().to_string(), "outside this session's folder"),
            (home.join(".aws").join("credentials").display().to_string(), "outside this session's folder"),
        ] {
            let e = read_within(std::slice::from_ref(&p), &proj_a, &confine).unwrap_err().to_string();
            assert!(e.contains(want), "{p}: {e}");
        }
        // A person's own `send --file` reads anywhere.
        assert_eq!(read(&[proj_b.join("other.md").display().to_string()], &proj_a).unwrap()[0].content, "other");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn saving_never_overwrites_and_keeps_every_file() {
        let d = temp();
        let dir = d.join("inbox").join("01FOLDER");
        // NFC and NFD é, and ß/ss: one name to a file system that folds them (macOS's does the first), two elsewhere.
        let files =
            check(vec![file("caf\u{e9}.md", "nfc"), file("cafe\u{301}.md", "nfd"), file("notes.md", "n")]).unwrap();
        let blobs = d.join("inbox").join(BLOBS);
        let saved = save(&dir, &files, &blobs).unwrap();
        let names: Vec<&str> = saved.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names.len(), 3);
        let on_disk: usize = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(on_disk, 3, "{names:?}");
        for (f, text) in saved.iter().zip(["nfc", "nfd", "n"]) {
            assert_eq!(std::fs::read_to_string(dir.join(&f.name)).unwrap(), text);
        }
        // A file already there under a name gets the next one, as a folding file system would make happen.
        std::fs::write(dir.join("x.md"), "first").unwrap();
        assert_eq!(save_one(&dir, &file("x.md", "second"), &blobs).unwrap(), "x-2.md");
        assert_eq!(std::fs::read_to_string(dir.join("x.md")).unwrap(), "first");
        // An existing folder is never written into or removed, and errors name no paths.
        let e = save(&dir, &files, &blobs).unwrap_err().to_string();
        assert!(!e.contains(&*d.display().to_string()), "{e}");
        assert_eq!(std::fs::read_to_string(dir.join("x.md")).unwrap(), "first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // An inbox folder left open is closed up again.
            let other = d.join("inbox").join("01OTHER");
            std::fs::set_permissions(d.join("inbox"), std::fs::Permissions::from_mode(0o755)).unwrap();
            save(&other, &files, &blobs).unwrap();
            assert_eq!(std::fs::metadata(d.join("inbox")).unwrap().permissions().mode() & 0o777, 0o700);
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt;
            let p = std::ffi::CString::new(dir.join("notes.md").as_os_str().as_bytes()).unwrap();
            let mut buf = [0u8; 64];
            // SAFETY: NUL-terminated names and a buffer of the length passed.
            let n = unsafe {
                libc::getxattr(p.as_ptr(), c"com.apple.quarantine".as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0)
            };
            assert!(n > 0 && buf[..n as usize].starts_with(b"0081;"), "no quarantine mark");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_quota_holds_per_sender_and_in_all() {
        let mut q = Quota::default();
        let t = Instant::now();
        let mb = 1 << 20;
        assert!(q.admit("bob", 375 * mb, 0, 0, t).is_ok());
        let e = q.admit("bob", 150 * mb, 375 * mb, 375 * mb, t).unwrap_err();
        assert!(e.contains("500 MB of files an hour from bob"), "{e}");
        // Another teammate has their own hour; an hour later bob has his again.
        assert!(q.admit("alice", 150 * mb, 375 * mb, 0, t).is_ok());
        assert!(q.admit("bob", 150 * mb, 525 * mb, 375 * mb, t + Duration::from_secs(3601)).is_ok());
        let e = q.admit("carol", mb, QUOTA_TOTAL, 0, t).unwrap_err();
        assert!(e.contains("2048 MB of teammates' files at most"), "{e}");
        // Nor does one teammate keep more than 1 GB of it, however slowly sent.
        let e = q.admit("bob", 125 * mb, 1000 * mb, 1000 * mb, t + Duration::from_secs(7300)).unwrap_err();
        assert!(e.contains("1024 MB of files from bob at most"), "{e}");
        assert!(q.admit("dave", 125 * mb, 1000 * mb, 0, t + Duration::from_secs(7300)).is_ok());
        // Asking whether files would fit takes none of the hour; what was fetched does, whatever became of it.
        let mut q = Quota::default();
        for _ in 0..3 {
            assert!(q.fits("erin", 400 * mb, 0, 0, t).is_ok());
        }
        q.took("erin", 400 * mb, t);
        assert!(q.fits("erin", 101 * mb, 0, 0, t).is_err());
        assert!(q.fits("erin", 100 * mb, 0, 0, t).is_ok());
    }

    #[test]
    fn inlined_files_keep_their_fences_and_fit_or_dont() {
        let files = vec![file("a.md", "```rust\nfn x() {}\n```\n"), file("b.txt", "plain")];
        let out = inline("see these", &files, "bob/api", 64 * 1024).unwrap();
        assert!(out.starts_with("see these\n\n(bob/api runs an older Starling"), "{out}");
        assert!(out.contains("a.md:\n````\n```rust\nfn x() {}\n```\n````"), "{out}");
        assert!(out.ends_with("b.txt:\n```\nplain\n```"), "{out}");
        assert_eq!(inline("x", &[file("a", &"y".repeat(100))], "bob/api", 100), None);
    }
}
