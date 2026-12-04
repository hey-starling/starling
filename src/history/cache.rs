//! What was read of agents' session files, kept in the history folder so the next look reads only what changed: for
//! each file, its size and modification time when read, how far it was read (whole lines only: a line still being
//! written is read once it ends), what it says of its session (`Meta`), and, for the sessions of a project looked at,
//! their entries (`entries/<file's hash>.jsonl`, appended to as the file grows), secrets already masked. A file of
//! another project is only read as far as it says where its session worked. A file gone is forgotten; a file or folder
//! that can't be read is told (`failed`, `sources`), not taken for one with nothing in it. Where the state folder can't
//! be written (a read-only home, a full disk), what is read is held in memory for this look. One process updates it
//! at a time (`lock`).

use super::{Entry, Meta, Roots, Tool, agy, claude, codex, write_atomic};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// Bumped when what is read of a file changes (or how secrets are masked): everything is read again, and the entries
/// kept before are deleted.
const VERSION: u32 = 3;
/// How far into a file to look for where its session worked, before giving up on it.
const HEAD_LINES: u64 = 400;
const HEAD_BYTES: u64 = 16 << 20;

/// A session file, where it was found.
#[derive(Debug, Clone)]
pub(super) struct Source {
    pub path: PathBuf,
    pub tool: Tool,
    /// A Claude Code or AGY subagent's file: the session it is in.
    pub parent: Option<String>,
    /// Metadata already known from the host index (`conversation_summaries.db` for AGY).
    pub id: Option<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
}

impl Source {
    fn zst(&self) -> bool {
        self.path.extension().is_some_and(|e| e == "zst")
    }

    /// A new session's meta: what the file's place or host index says.
    fn fresh(&self) -> Meta {
        let id = self.id.clone().or_else(|| {
            (self.tool == Tool::Claude)
                .then(|| self.path.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .flatten()
        });
        Meta { id, cwd: self.cwd.clone(), title: self.title.clone(), parent: self.parent.clone(), ..Meta::default() }
    }

    fn line(&self, meta: &mut Meta, bytes: &[u8], no: u64, out: &mut Vec<Entry>) {
        match self.tool {
            Tool::Codex => codex::line(meta, bytes, no, out),
            Tool::Claude => claude::line(meta, bytes, no, out),
            Tool::Agy => agy::line(meta, bytes, no, out),
        }
    }

    fn placed(&self, meta: &Meta) -> bool {
        match self.tool {
            Tool::Codex => codex::placed(meta),
            Tool::Claude => claude::placed(meta),
            Tool::Agy => agy::placed(meta),
        }
    }
}

/// Every session file of all supported agents; and the folders or DBs that are there but couldn't be read, and why:
/// the sessions in them aren't gone. A folder that isn't there is an agent not used here (or a session without
/// subagents): no failure.
pub(super) fn sources(roots: &Roots) -> (Vec<Source>, Vec<(PathBuf, String)>) {
    let mut out = Vec::new();
    let mut lister = Lister::default();
    for dir in [roots.codex.join("sessions"), roots.codex.join("archived_sessions")] {
        lister.walk(&dir, 4, &mut |p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if name.starts_with("rollout-") && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")) {
                out.push(Source {
                    path: p.to_path_buf(),
                    tool: Tool::Codex,
                    parent: None,
                    id: None,
                    cwd: None,
                    title: None,
                });
            }
        });
    }
    for project in lister.list(&roots.claude.join("projects")) {
        for p in lister.list(&project) {
            if p.extension().is_some_and(|e| e == "jsonl") {
                out.push(Source { path: p, tool: Tool::Claude, parent: None, id: None, cwd: None, title: None });
            } else if p.is_dir() {
                let parent = p.file_name().map(|n| n.to_string_lossy().into_owned());
                for a in lister.list(&p.join("subagents")) {
                    let name = a.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                    if name.starts_with("agent-") && name.ends_with(".jsonl") {
                        out.push(Source {
                            path: a,
                            tool: Tool::Claude,
                            parent: parent.clone(),
                            id: None,
                            cwd: None,
                            title: None,
                        });
                    }
                }
            }
        }
    }
    out.extend(agy::sources(&roots.agy, &mut lister.failed));
    (out, lister.failed)
}

/// Lists folders, keeping what couldn't be listed.
#[derive(Default)]
struct Lister {
    failed: Vec<(PathBuf, String)>,
}

impl Lister {
    fn list(&mut self, dir: &Path) -> Vec<PathBuf> {
        let read = match std::fs::read_dir(dir) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                self.failed.push((dir.to_path_buf(), e.to_string()));
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for e in read {
            match e {
                Ok(e) => out.push(e.path()),
                Err(e) => self.failed.push((dir.to_path_buf(), e.to_string())),
            }
        }
        out
    }

    fn walk(&mut self, dir: &Path, depth: u32, f: &mut impl FnMut(&Path)) {
        for p in self.list(dir) {
            if p.is_dir() {
                if depth > 0 {
                    self.walk(&p, depth - 1, f);
                }
            } else {
                f(&p);
            }
        }
    }
}

/// Where the session in `src` was started, as the start of its file says.
pub(super) fn folder_of(src: &Source) -> Option<String> {
    let mut meta = src.fresh();
    let mut scratch = Vec::new();
    read_lines(&src.path, src.zst(), 0, 0, |bytes, no| {
        src.line(&mut meta, bytes, no, &mut scratch);
        scratch.clear();
        !src.placed(&meta) && no < HEAD_LINES
    })
    .ok()?;
    meta.cwd
}

/// All of `src`'s entries, read now.
fn read_all(src: &Source) -> std::io::Result<(Vec<Entry>, Meta, u64, u64)> {
    let mut meta = src.fresh();
    let mut entries = Vec::new();
    let (offset, lines) = read_lines(&src.path, src.zst(), 0, 0, |bytes, no| {
        src.line(&mut meta, bytes, no, &mut entries);
        true
    })?;
    Ok((entries, meta, offset, lines))
}

/// What was read of one file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct FileState {
    pub tool: Tool,
    pub size: u64,
    /// Its modification time when read (ns since the epoch).
    pub modified: i64,
    /// How much of it was read: whole lines.
    pub offset: u64,
    pub lines: u64,
    /// Its entries were read (else only its head, for where its session worked).
    pub full: bool,
    pub meta: Meta,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    version: u32,
    files: HashMap<String, FileState>,
}

pub(super) struct Cache {
    dir: PathBuf,
    index: Index,
    changed: bool,
    /// Files read whose entries couldn't be kept: held here for this look instead.
    held: HashMap<String, Vec<Entry>>,
    /// Files that couldn't be read this time, and why.
    pub failed: Vec<(PathBuf, String)>,
    /// Held while it is updated.
    _lock: Option<crate::util::Lock>,
}

fn stat(path: &Path) -> Option<(u64, i64)> {
    let m = std::fs::metadata(path).ok()?;
    let modified = m.modified().ok()?.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64);
    m.is_file().then_some((m.len(), modified))
}

impl Cache {
    /// The cache in `dir`, held until `save`. Without one (a folder that can't be written), everything is read now and
    /// nothing kept.
    pub fn at(dir: PathBuf) -> Cache {
        let _ = std::fs::create_dir_all(dir.join("entries"));
        let lock = crate::util::lock(&dir.join("lock"), true).ok().flatten();
        let kept = std::fs::read(dir.join("index.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Index>(&b).ok())
            .filter(|i| i.version == VERSION);
        // Starting over: entries kept by an earlier version (or for an index lost since) go, unmasked ones among them.
        let index = kept.unwrap_or_else(|| {
            let _ = std::fs::remove_dir_all(dir.join("entries"));
            let _ = std::fs::create_dir_all(dir.join("entries"));
            Index { version: VERSION, files: HashMap::new() }
        });
        Cache { dir, index, changed: false, held: HashMap::new(), failed: Vec::new(), _lock: lock }
    }

    fn key(path: &Path) -> String {
        path.display().to_string()
    }

    fn entries_file(&self, path: &Path) -> PathBuf {
        let hash = blake3::hash(Self::key(path).as_bytes()).to_hex();
        self.dir.join("entries").join(format!("{}.jsonl", &hash[..32]))
    }

    /// What `src` says of where its session worked, reading as little of it as that takes. `None`: it is gone, or
    /// says nothing yet.
    pub fn look(&mut self, src: &Source) -> Option<&FileState> {
        let key = Self::key(&src.path);
        let Some((size, modified)) = stat(&src.path) else {
            self.forget(&src.path);
            return None;
        };
        let known = self.index.files.get(&key).is_some_and(|st| {
            // Where a session worked doesn't change as its file grows.
            (st.size == size && st.modified == modified) || st.full || src.placed(&st.meta)
        });
        if !known {
            let mut meta = src.fresh();
            if !src.placed(&meta) {
                let mut scratch = Vec::new();
                let mut bytes_read = 0;
                let read = read_lines(&src.path, src.zst(), 0, 0, |bytes, no| {
                    src.line(&mut meta, bytes, no, &mut scratch);
                    scratch.clear();
                    bytes_read += bytes.len() as u64;
                    !src.placed(&meta) && no < HEAD_LINES && bytes_read < HEAD_BYTES
                });
                if let Err(e) = read {
                    self.failed.push((src.path.clone(), e.to_string()));
                    return None;
                }
            }
            let st = FileState { tool: src.tool, size, modified, offset: 0, lines: 0, full: false, meta };
            self.index.files.insert(key.clone(), st);
            self.changed = true;
        }
        self.index.files.get(&key)
    }

    /// `src` read whole: what was appended since the last read, or all of it if it was rewritten. `None`: it is gone,
    /// or couldn't be read (`failed` says why).
    pub fn read(&mut self, src: &Source) -> Option<FileState> {
        let key = Self::key(&src.path);
        let Some((size, modified)) = stat(&src.path) else {
            self.forget(&src.path);
            return None;
        };
        let had = self.index.files.get(&key).filter(|st| st.full).cloned();
        if let Some(st) = &had
            && st.size == size
            && (st.modified == modified || !src.zst())
        {
            if st.modified != modified {
                self.index.files.get_mut(&key)?.modified = modified;
                self.changed = true;
            }
            return self.index.files.get(&key).cloned();
        }
        // Appended to: read on from where the last read stopped, if that still ends a line there.
        let from = had.as_ref().filter(|st| !src.zst() && size > st.size && ends_line(&src.path, st.offset));
        let (offset, lines, mut meta) = match from {
            Some(st) => (st.offset, st.lines, st.meta.clone()),
            None => (0, 0, src.fresh()),
        };
        let mut entries = Vec::new();
        let read = read_lines(&src.path, src.zst(), offset, lines, |bytes, no| {
            src.line(&mut meta, bytes, no, &mut entries);
            true
        });
        let (offset, lines) = match read {
            Ok(r) => r,
            Err(e) => {
                self.failed.push((src.path.clone(), e.to_string()));
                return None;
            }
        };
        let file = self.entries_file(&src.path);
        let written = match from {
            Some(_) => append(&file, &entries),
            None => write_atomic(&file, &lines_of(&entries)),
        };
        if written.is_err() {
            // Not kept (the state folder can't be written): held for this look, all of it, and read again next time.
            self.forget(&src.path);
            let (entries, meta, offset, lines) = match from {
                Some(_) => match read_all(src) {
                    Ok(r) => r,
                    Err(e) => {
                        self.failed.push((src.path.clone(), e.to_string()));
                        return None;
                    }
                },
                None => (entries, meta, offset, lines),
            };
            self.held.insert(key, entries);
            return Some(FileState { tool: src.tool, size, modified, offset, lines, full: true, meta });
        }
        let st = FileState { tool: src.tool, size, modified, offset, lines, full: true, meta };
        self.index.files.insert(key, st.clone());
        self.changed = true;
        Some(st)
    }

    /// The entries read of `src`: those kept, or held; read from the file again if what was kept can't be read
    /// (removed meanwhile, say). An error only if the session's own file can't be read either. Lines that don't parse
    /// (one being written by another process) are passed over.
    pub fn entries(&self, src: &Source) -> std::io::Result<Vec<Entry>> {
        if let Some(held) = self.held.get(&Self::key(&src.path)) {
            return Ok(held.clone());
        }
        match File::open(self.entries_file(&src.path)) {
            Ok(f) => Ok(BufReader::new(f)
                .lines()
                .map_while(Result::ok)
                .filter_map(|l| serde_json::from_str(&l).ok())
                .collect()),
            Err(_) => read_all(src).map(|(entries, ..)| entries),
        }
    }

    fn forget(&mut self, path: &Path) {
        if self.index.files.remove(&Self::key(path)).is_some() {
            let _ = std::fs::remove_file(self.entries_file(path));
            self.changed = true;
        }
    }

    /// Forgets files that are gone: those not among `found`.
    pub fn keep_only(&mut self, found: &[Source]) {
        let have: std::collections::HashSet<String> = found.iter().map(|s| Self::key(&s.path)).collect();
        let gone: Vec<String> = self.index.files.keys().filter(|k| !have.contains(*k)).cloned().collect();
        for k in gone {
            self.forget(Path::new(&k));
        }
    }

    /// Writes what changed, and lets another process update it: what was read stays readable (an entries file is
    /// only ever appended to or replaced whole).
    pub fn save(&mut self) {
        if self.changed
            && write_atomic(&self.dir.join("index.json"), &serde_json::to_vec(&self.index).unwrap_or_default()).is_ok()
        {
            self.changed = false;
        }
        self._lock = None;
    }
}

fn lines_of(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::new();
    for e in entries {
        if let Ok(mut l) = serde_json::to_vec(e) {
            l.push(b'\n');
            out.extend(l);
        }
    }
    out
}

fn append(file: &Path, entries: &[Entry]) -> std::io::Result<()> {
    let mut f = File::options().create(true).append(true).open(file)?;
    f.write_all(&lines_of(entries))
}

/// Whether the byte before `offset` ends a line: the file was only appended to since it was read that far.
fn ends_line(path: &Path, offset: u64) -> bool {
    if offset == 0 {
        return true;
    }
    let mut b = [0u8];
    File::open(path).and_then(|mut f| f.seek(SeekFrom::Start(offset - 1)).and_then(|_| f.read_exact(&mut b))).is_ok()
        && b[0] == b'\n'
}

/// Calls `f` with each whole line of `path` from byte `offset` (and the line's number, after `lines` already read)
/// until it returns false. Returns how far that read and how many lines: a last line without its newline is left for
/// next time, unless the file is compressed (written whole). Reads as it goes: files run to gigabytes.
fn read_lines(
    path: &Path,
    zst: bool,
    offset: u64,
    lines: u64,
    mut f: impl FnMut(&[u8], u64) -> bool,
) -> std::io::Result<(u64, u64)> {
    let file = File::open(path)?;
    let mut reader: Box<dyn BufRead> = if zst {
        let decoder = ruzstd::decoding::StreamingDecoder::new(file).map_err(std::io::Error::other)?;
        Box::new(BufReader::with_capacity(1 << 20, decoder))
    } else {
        let mut file = file;
        file.seek(SeekFrom::Start(offset))?;
        Box::new(BufReader::with_capacity(1 << 20, file))
    };
    let (mut at, mut no) = (if zst { 0 } else { offset }, lines);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = match reader.read_until(b'\n', &mut buf) {
            Ok(n) => n,
            // A compressed file cut short: what came before it stands.
            Err(_) if zst => break,
            Err(e) => return Err(e),
        };
        if n == 0 || (!zst && buf.last() != Some(&b'\n')) {
            break;
        }
        at += n as u64;
        no += 1;
        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !line.is_empty() && !f(line, no) {
            break;
        }
    }
    Ok((at, no))
}
