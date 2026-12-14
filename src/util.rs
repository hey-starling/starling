use std::{fs::File, path::Path};

/// Runs `f`, which blocks its thread, out of the async runtime's way when on one of its worker threads: the tasks queued
/// on that worker (one just woken among them, which no other worker would take) go on elsewhere meanwhile. On a runtime
/// of one thread there is nowhere else, so there, as off a runtime, it just runs.
pub fn blocking<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Short machine name: `Sams-MacBook-Pro.local` -> `sams-macbook-pro`. `REASON_NETWORK_MACHINE` overrides it.
pub fn hostname() -> String {
    if let Some(name) = crate::paths::env_var("MACHINE").ok().map(|n| slug(&n)).filter(|n| !n.is_empty()) {
        return name;
    }
    let raw = system_hostname();
    let short = raw.split('.').next().unwrap_or_default();
    let s = slug(short);
    if s.is_empty() { "machine".into() } else { s }
}

#[cfg(unix)]
fn system_hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc == 0 {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        String::new()
    }
}

#[cfg(windows)]
fn system_hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::{Foundation::*, System::Threading::*};
    // SAFETY: a handle we open, look at without waiting, and close.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        CloseHandle(h);
        alive
    }
}

/// How long ago this process started, by the system's record of it: a slow start (the system checking a program on
/// its first run, a machine under load) counts, though `main` came late. None where that can't be read.
pub fn since_start() -> Option<std::time::Duration> {
    started(std::process::id()).and_then(|at| std::time::SystemTime::now().duration_since(at).ok())
}

/// When process `pid` (one of this user's) started, by the system's record of it. None where that can't be read.
#[cfg(target_os = "macos")]
pub fn started(pid: u32) -> Option<std::time::SystemTime> {
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: a plain C struct, all zeroes until the call fills it in.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    // SAFETY: asks about a process, into a buffer of the size it is told.
    let got =
        unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (got == size).then(|| {
        std::time::UNIX_EPOCH
            + std::time::Duration::from_secs(info.pbi_start_tvsec)
            + std::time::Duration::from_micros(info.pbi_start_tvusec)
    })
}

/// From `/proc`: when it started, in clock ticks after boot (`stat`'s 22nd field), against how long ago that was.
#[cfg(target_os = "linux")]
pub fn started(pid: u32) -> Option<std::time::SystemTime> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Its 2nd field, the program's name in parentheses, may hold spaces: the 3rd starts after the last `)`.
    let ticks: f64 = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()?;
    // SAFETY: reads a constant of the system's.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let up: f64 = std::fs::read_to_string("/proc/uptime").ok()?.split_whitespace().next()?.parse().ok()?;
    let ago = up - ticks / (hz > 0).then_some(hz as f64)?;
    std::time::SystemTime::now().checked_sub(std::time::Duration::try_from_secs_f64(ago.max(0.0)).ok()?)
}

#[cfg(windows)]
pub fn started(pid: u32) -> Option<std::time::SystemTime> {
    use windows_sys::Win32::{Foundation::*, System::Threading::*};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: a handle we open only to read its times, and close; four FILETIMEs it fills in.
    let ok = unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let ok = GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user);
        CloseHandle(h);
        ok
    };
    if ok == 0 {
        return None;
    }
    // In 100 ns since 1601.
    let at = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let unix = at.checked_sub(116_444_736_000_000_000)?;
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(unix.saturating_mul(100)))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub fn started(_pid: u32) -> Option<std::time::SystemTime> {
    None
}

#[cfg(unix)]
pub fn parent_pid() -> u32 {
    unsafe { libc::getppid() as u32 }
}

#[cfg(windows)]
pub fn parent_pid() -> u32 {
    process(std::process::id()).map_or(0, |(ppid, _)| ppid)
}

/// A running process's parent and program name (`zsh`, `cmd`).
#[cfg(unix)]
pub fn process(pid: u32) -> Option<(u32, String)> {
    let out = std::process::Command::new("ps").args(["-o", "ppid=,comm=", "-p", &pid.to_string()]).output().ok()?;
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (ppid, comm) = line.split_once(' ')?;
    let name = comm.trim().rsplit('/').next().unwrap_or_default().trim_start_matches('-');
    Some((ppid.trim().parse().ok()?, name.to_string()))
}

/// The program a running process runs, by its full path.
#[cfg(target_os = "macos")]
pub fn process_exe(pid: u32) -> Option<std::path::PathBuf> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is as large as the call is told it is.
    let n = unsafe { libc::proc_pidpath(pid as libc::c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(std::path::PathBuf::from(String::from_utf8(buf).ok()?))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn process_exe(pid: u32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(windows)]
pub fn process_exe(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
    };
    // SAFETY: a handle we open and close; the buffer is as large as the call is told it is.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        (ok != 0).then(|| std::ffi::OsString::from_wide(&buf[..len as usize]).into())
    }
}

#[cfg(windows)]
pub fn process(pid: u32) -> Option<(u32, String)> {
    use windows_sys::Win32::{Foundation::*, System::Diagnostics::ToolHelp::*};
    // SAFETY: walks a snapshot we take and close; the entry is sized as the API asks.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        let mut more = Process32FirstW(snap, &mut e) != 0;
        while more && found.is_none() {
            if e.th32ProcessID == pid {
                let exe = &e.szExeFile[..e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len())];
                let name = String::from_utf16_lossy(exe).to_lowercase();
                found = Some((e.th32ParentProcessID, name.strip_suffix(".exe").unwrap_or(&name).to_string()));
            }
            more = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
        found
    }
}

/// Lowercase letters, digits and single dashes: a name that is safe in an address. Letters of other scripts are
/// transliterated first (`José` -> `jose`, `代码` -> `dai-ma`), so the address stays plain ASCII, which every version
/// accepts. A character it can't transliterate (unassigned, private use) is a separator, like punctuation and control
/// characters, so only a name without a letter or digit in any script it knows comes out empty.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    // One character at a time, so a long name (teammates' names arrive up to megabytes long) costs no more than what is
    // kept: one character can become up to 41. (deunicode maps control characters to nothing, which would run the
    // words on either side together, so they are told apart first.)
    for c in
        s.chars().flat_map(|c| if c.is_control() { " " } else { deunicode::deunicode_char(c).unwrap_or(" ") }.chars())
    {
        if out.len() > 40 {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    // `out` is ASCII, so this cuts between characters; a dash left at the cut goes too.
    out.truncate(40);
    out.trim_end_matches('-').to_string()
}

/// The name `name` (a slug) was made from, as its owner wrote it: `written` as one line, when it is in another script
/// (else the slug says it all) and slugs to `name` read any way its characters can be (`pinyin::spellings`), dashes
/// aside (`陈汉斌` for `chen-han-bin`, `chenhanbin`, or `chen-yi-bin` as deunicode reads it). It is only ever shown and
/// searched beside `name`, so one that spells another (`春林` for `alex`) is no one's: it finds no more than the pinyin
/// would.
pub fn original(written: &str, name: &str) -> Option<String> {
    let written = one_line(written, 40);
    let name = bare(name);
    let spelled = || crate::pinyin::spellings(&written).iter().any(|s| bare(s) == name);
    (!written.is_ascii() && !name.is_empty() && spelled()).then_some(written)
}

/// The most characters a nickname keeps.
pub const NICKNAME_MAX: usize = 20;

/// What a nickname can't have: it would make it look like more than a name beside the account it is shown with
/// (`春林（chunlin）`, `春林 · chunlin`, `@chunlin`, `chunlin/api`), or quote it as code.
const NOT_IN_NICKNAMES: &str = "()（）[]［］【】〔〕〖〗{}｛｝<>＜＞《》〈〉「」『』﹙﹚｟｠@＠/／\\＼·・•‧∙⋅|｜`";

/// Characters that show nothing (zero-width ones, fillers, tags), or turn the text after them around (`U+202E`): with
/// them a name can look like another.
fn invisible(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F
            | 0x1160
            | 0x17B4
            | 0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE007F
    )
}

/// A name someone chose, shown beside the account it is someone's (a nickname, a machine's label): plain text on one
/// line, without control or invisible characters and without what can't be in one (`NOT_IN_NICKNAMES`), its spaces
/// collapsed, at most `max` characters.
pub fn plain_name(written: &str, max: usize) -> String {
    let kept: String = written
        .chars()
        .filter(|&c| !invisible(c))
        .map(|c| if c.is_control() || NOT_IN_NICKNAMES.contains(c) { ' ' } else { c })
        .collect();
    let one: String = kept.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect();
    one.trim_end().to_string()
}

/// A nickname as it is kept and shown (`plain_name`), at most `NICKNAME_MAX` characters.
pub fn nickname(written: &str) -> String {
    plain_name(written, NICKNAME_MAX)
}

/// Why `written` can't be a nickname as it is, where `nickname` would change more than its spaces.
pub fn nickname_problem(written: &str) -> Option<String> {
    let spaced = written.split_whitespace().collect::<Vec<_>>().join(" ");
    if spaced.chars().count() > NICKNAME_MAX {
        return Some(format!("昵称最多 {NICKNAME_MAX} 个字"));
    }
    (nickname(written) != spaced).then(|| {
        "昵称里不能有括号、@、/、\\、·、|、` 这些符号，也不能有换行和看不见的字符：它们会让昵称看起来像账号".into()
    })
}

/// Why `typed` can't be the nickname it would be taken as beside `person` (`person_name`): none where it is no
/// nickname at all, only that account written out (`christopher-montgomery`, whatever its length).
pub fn nickname_problem_as(typed: &str, person: &str) -> Option<String> {
    is_nickname(typed, person).then(|| nickname_problem(typed)).flatten()
}

/// Whether `written` says more than `person`, the account, written out (`Chen-Han-Bin` for `chen-han-bin` doesn't):
/// as a whole, before a nickname's length is held to, so a long account is never taken for a nickname.
fn is_nickname(written: &str, person: &str) -> bool {
    let whole = plain_name(written, usize::MAX);
    !whole.is_empty() && !(whole.is_ascii() && bare(&whole) == bare(person))
}

/// A person's nickname (`陈汉斌`, `老陈`, `Max`), as `nickname` keeps it: anything they chose, which others may have too.
/// None where nothing is left, or where it is only the account they go by (`person`) written another way (`Chen-Han-Bin`
/// for `chen-han-bin`). It is only ever shown beside `person` (`person_shown`), and never sent to: two people of the
/// same nickname are told apart by their accounts.
pub fn person_name(written: &str, person: &str) -> Option<String> {
    is_nickname(written, person).then(|| nickname(written))
}

/// The account of someone else in `people` that `nickname` names as a word of its own (`chunlin`, `Chun Lin`,
/// `春林chunlin`, `chunlin!`): a run of Latin letters, digits, spaces, `-`, `_` and `.` that reads as their account,
/// those aside. Nobody goes by another's account, which `@` takes as theirs.
pub fn names_another<'a>(nickname: &str, person: &str, people: &'a [String]) -> Option<&'a String> {
    let runs = nickname.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.')));
    let words: Vec<String> = runs.map(bare).filter(|w| !w.is_empty()).collect();
    people.iter().filter(|p| bare(p) != bare(person)).find(|p| words.contains(&bare(p)))
}

/// A person as they are shown: their name as written where it is known, with the name they go by beside it
/// (`陈汉斌（chenhanbin1101）`); else that name alone.
pub fn person_shown(person: &str, written: Option<&str>) -> String {
    match written {
        Some(w) => format!("{w}（{person}）"),
        None => person.to_string(),
    }
}

/// `s` in Unicode's composed form (NFC): a file name in another script as it was written, whichever form the file
/// system gives it back in (HFS+ decomposes `é`).
pub fn nfc(s: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(s).into_owned()
}

/// Its ASCII letters and digits alone, lowercase.
pub fn bare(s: &str) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// `<base>-<suffix>` as a slug of at most 40 characters: both are slugged and the base is cut to make room, so the name
/// is whole as written and teammates, who slug every name they receive, see the same one.
pub fn joined(base: &str, suffix: &str) -> String {
    let (base, suffix) = (slug(base), slug(suffix));
    // A slug is ASCII, so this cuts between characters.
    let base = base[..base.len().min(39usize.saturating_sub(suffix.len()))].trim_end_matches('-');
    match (base.is_empty(), suffix.is_empty()) {
        (true, _) => suffix,
        (_, true) => base.to_string(),
        _ => format!("{base}-{suffix}"),
    }
}

/// Compact age: `45s`, `12m`, `3h`, `2d`.
pub fn ago(then_ms: i64, now_ms: i64) -> String {
    let s = ((now_ms - then_ms) / 1000).max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

/// `path`'s components as paths are compared: the drive or share it is on in one form, whichever it is written in, and
/// the rest as it is. On Windows canonicalizing gives the verbatim form (`\\?\C:\…`, `\\?\UNC\server\share\…`), a
/// session or a person the ordinary one (`C:\…`, `\\server\share\…`): both are on the same drive (its letter in either
/// case) or share. The names after it are never normalized (`repo.` stays `repo.`: in the verbatim form that is a
/// folder of its own), so two paths compare the same only where they name the same thing. Paths are kept and used as
/// they are; this is only for comparing them.
pub fn compared(path: &Path) -> Vec<std::ffi::OsString> {
    use std::path::Component;
    let mut out = Vec::new();
    let mut share = false;
    for c in path.components() {
        match c {
            Component::Prefix(p) => {
                share = matches!(p.kind(), std::path::Prefix::UNC(..) | std::path::Prefix::VerbatimUNC(..));
                out.push(root(p));
            }
            // A share's root goes with it, written or not.
            Component::RootDir if share => {}
            c => out.push(c.as_os_str().to_owned()),
        }
    }
    out
}

/// Whether `path` is `folder` or in it, both as `compared` has them.
pub fn within(path: &Path, folder: &Path) -> bool {
    compared(path).starts_with(&compared(folder))
}

/// The drive or share `prefix` is on, in one form (`compared`): `C:` for `C:` and `\\?\C:` (or `c:`), `\\server\share`
/// for that and `\\?\UNC\server\share`. Any other prefix as it is.
pub fn root(prefix: std::path::PrefixComponent) -> std::ffi::OsString {
    use std::{ffi::OsStr, path::Prefix};
    match prefix.kind() {
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => format!("{}:", char::from(d.to_ascii_uppercase())).into(),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            [OsStr::new(r"\\"), server, OsStr::new(r"\"), share].into_iter().collect()
        }
        _ => prefix.as_os_str().to_owned(),
    }
}

/// The ordinary spelling of the verbatim path `path` (`\\?\C:\…` is `C:\…`, `\\?\UNC\server\share\…` is
/// `\\server\share\…`), if that names the same file; `None` for any other path. For writing a path where a person
/// reads it (a project in the config file), never for comparing (`compared`). Windows takes a verbatim path as it is
/// but reads an ordinary one through its normalization
/// (<https://learn.microsoft.com/dotnet/standard/io/file-path-formats#path-normalization>): it drops a name's trailing
/// dots and spaces, takes `.` and `..` as steps and `/` as `\`, a name like `CON` or `nul.txt` as a device, and refuses
/// a path past `MAX_PATH`. So `\\?\C:\work\repo.` is a folder of its own, but `C:\work\repo.` is `C:\work\repo`. Only a
/// path none of that changes is spelled the ordinary way; for anything else this is `None` too.
pub fn ordinary_path(path: &str) -> Option<String> {
    let (plain, names, least) = match path.strip_prefix(r"\\?\UNC\") {
        // `\\server\share` at least.
        Some(unc) => (format!(r"\\{unc}"), unc, 2),
        None => {
            let rest = path.strip_prefix(r"\\?\")?;
            let drive = rest.as_bytes().get(..3)?;
            if !(drive[0].is_ascii_alphabetic() && drive[1] == b':' && drive[2] == b'\\') {
                return None;
            }
            (rest.to_string(), &rest[3..], 0)
        }
    };
    // A closing `\` (as in `C:\`) names nothing more.
    let names = names.strip_suffix('\\').unwrap_or(names);
    let names: Vec<&str> = if names.is_empty() { Vec::new() } else { names.split('\\').collect() };
    let same = names.len() >= least
        && names.iter().all(|n| ordinary_name(n))
        // `MAX_PATH` (260) with the closing nul.
        && plain.encode_utf16().count() < 260;
    same.then_some(plain)
}

/// Whether Win32 takes the file name `name` as it is (`ordinary_path`).
fn ordinary_name(name: &str) -> bool {
    const DEVICES: [&str; 32] = [
        "CON", "CONIN$", "CONOUT$", "PRN", "AUX", "NUL", "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6",
        "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7",
        "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
    ];
    // `con.txt` and `con .txt` are the device as much as `con` is.
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c))
        && !DEVICES.iter().any(|d| stem.eq_ignore_ascii_case(d))
}

pub fn tilde(path: &str) -> String {
    let home = crate::paths::user_home();
    match Path::new(path).strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        Err(_) => path.into(),
    }
}

/// Takes an exclusive lock on `path` (waiting for it if `wait`) and writes our pid into it. `None` means
/// someone else holds it.
pub fn lock(path: &Path, wait: bool) -> std::io::Result<Option<Lock>> {
    use std::io::Write;
    let Some(file) = acquire(path, wait)? else { return Ok(None) };
    let mut lock = Lock { file };
    lock.file.set_len(0)?;
    write!(lock.file, "{}", std::process::id())?;
    Ok(Some(lock))
}

/// A lock from `lock`, held until dropped.
pub struct Lock {
    file: File,
}

/// Let go of on drop, not when the file closes: a process another thread is starting shares the file until it runs
/// its program, and the lock with it.
#[cfg(unix)]
impl Drop for Lock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[cfg(unix)]
fn acquire(path: &Path, wait: bool) -> std::io::Result<Option<File>> {
    use std::os::fd::AsRawFd;
    let f = File::options().create(true).truncate(false).write(true).open(path)?;
    let flags = if wait { libc::LOCK_EX } else { libc::LOCK_EX | libc::LOCK_NB };
    // A client checking whether a daemon runs holds the lock for an instant: try again before giving up.
    let mut tries = 0;
    while unsafe { libc::flock(f.as_raw_fd(), flags) } != 0 {
        tries += 1;
        if tries == 3 {
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Ok(Some(f))
}

/// On Windows the lock is the open file itself, shared only for reading: until we exit, nobody else can open it to
/// write (another daemon, or `locked`), and anyone can read our pid. `wait` waits for the daemon that has it now,
/// then gives up if another got there first, so daemons waiting to take over can't pile up.
#[cfg(windows)]
fn acquire(path: &Path, wait: bool) -> std::io::Result<Option<File>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::{Foundation::ERROR_SHARING_VIOLATION, Storage::FileSystem::FILE_SHARE_READ};
    if wait && locked(path) {
        let pid = std::fs::read_to_string(path).ok().and_then(|s| s.trim().parse().ok());
        while pid.is_some_and(pid_alive) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    // As above, a client's check holds it for an instant.
    let mut tries = 0;
    loop {
        match File::options().create(true).truncate(false).write(true).share_mode(FILE_SHARE_READ).open(path) {
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {}
            r => return r.map(Some),
        }
        tries += 1;
        if tries == 3 {
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Whether someone holds the lock at `path`.
#[cfg(unix)]
pub fn locked(path: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(file) = File::open(path) else { return false };
    // As a `Lock`, so the shared lock we may take here lasts only this instant.
    let f = Lock { file };
    unsafe { libc::flock(f.file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) != 0 }
}

#[cfg(windows)]
pub fn locked(path: &Path) -> bool {
    let held = windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32;
    File::options().write(true).open(path).is_err_and(|e| e.raw_os_error() == Some(held))
}

#[cfg(unix)]
pub fn chmod(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Text from a teammate as one printable line: no control characters (escape sequences, newlines), at most `max`
/// characters.
pub fn one_line(s: &str, max: usize) -> String {
    let t: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect()
}

/// `one_line`, marked with … where it is cut: the start of a teammate's text, for its person to recognize at a glance.
pub fn excerpt(s: &str, max: usize) -> String {
    let line = one_line(s, max + 1);
    if line.chars().count() <= max { line } else { format!("{}…", line.chars().take(max).collect::<String>()) }
}

/// Text from a teammate with control characters (escape sequences) removed, keeping newlines and tabs.
pub fn printable(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').collect()
}

/// A build run from a source tree (`target/…`): it never updates itself or moves anything over.
pub fn from_source() -> bool {
    current_exe().is_ok_and(|p| p.components().any(|c| c.as_os_str() == "target"))
}

/// This program's path. After an update replaces the file, Linux reports the old one as `<path> (deleted)`; the
/// new binary is at `<path>`. (Windows, where the update moves the old one aside, reports `<path>` as it was.)
pub fn current_exe() -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(std::path::PathBuf::from).unwrap_or(exe))
}

/// Raises this process's soft limit on open files to `want`, or its hard limit if that is lower. The old and new
/// limits, when it changed.
#[cfg(unix)]
pub fn raise_open_files(want: u64) -> Option<(libc::rlim_t, libc::rlim_t)> {
    let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit and setrlimit only read and write the struct passed.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return None;
    }
    let (old, target) = (lim.rlim_cur, (want as libc::rlim_t).min(lim.rlim_max));
    if old >= target {
        return None;
    }
    lim.rlim_cur = target;
    // SAFETY: as above.
    (unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) } == 0).then_some((old, target))
}

/// `2026-10-23T08:30:51.101Z` (or with `+08:00`) as ms since the epoch: the times agents write in their transcripts.
pub fn rfc3339_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r)?.parse().ok() };
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' {
        return None;
    }
    let (y, mo, d, h, mi, sec) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    let mut rest = &s[19..];
    let mut ms = 0;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits = frac.bytes().take_while(u8::is_ascii_digit).count();
        let first: String = frac[..digits].chars().chain("000".chars()).take(3).collect();
        ms = first.parse::<i64>().ok()?;
        rest = &frac[digits..];
    }
    let offset = match rest.as_bytes() {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), ..] if rest.len() == 6 => {
            let m = rest.get(1..3)?.parse::<i64>().ok()? * 60 + rest.get(4..6)?.parse::<i64>().ok()?;
            if *sign == b'+' { m } else { -m }
        }
        _ => return None,
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let (y, m) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(((days * 86_400 + h * 3_600 + mi * 60 + sec - offset * 60) * 1_000) + ms)
}

/// The arguments the process `pid` was started with, as it got them (not as `ps` joins them), where this platform
/// tells: what flags an agent's session runs with.
pub fn process_args(pid: u32) -> Option<Vec<String>> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        Some(
            raw.split(|&b| b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect(),
        )
    }
    #[cfg(target_os = "macos")]
    {
        // KERN_PROCARGS2: argc, the executable's path, padding, then argc NUL-ended arguments (then the environment).
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
        let mut size: libc::size_t = 0;
        // SAFETY: sysctl with a null buffer only writes the size it needs into `size`.
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) } != 0 {
            return None;
        }
        let mut buf = vec![0u8; size];
        // SAFETY: `buf` has room for `size` bytes, which sysctl writes at most.
        let got =
            unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) };
        if got != 0 || size < 4 {
            return None;
        }
        let argc = i32::from_ne_bytes(buf[..4].try_into().ok()?) as usize;
        let mut rest = &buf[4..size];
        let exe_end = rest.iter().position(|&b| b == 0)?;
        rest = &rest[exe_end..];
        let start = rest.iter().position(|&b| b != 0)?;
        let args: Vec<String> =
            rest[start..].split(|&b| b == 0).take(argc).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        (args.len() == argc).then_some(args)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// The pid of a process that has ended, on any platform: this test program, listing its tests.
#[cfg(test)]
pub fn ended_pid() -> u32 {
    let mut p = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--list")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    p.wait().unwrap();
    p.id()
}

/// A process that runs until it is killed (and waited for), on any platform: this test program, running only a test
/// that waits (`tests::runs_until_killed`).
#[cfg(test)]
pub fn running_child() -> std::process::Child {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "util::tests::runs_until_killed"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

/// Writes an executable test script through a child process on Unix so this multi-threaded test runner never holds a
/// writable file descriptor on `path` (preventing Linux/macOS `ETXTBSY` when another parallel test thread forks).
#[cfg(test)]
pub fn write_test_executable(path: &std::path::Path, body: &str) {
    #[cfg(unix)]
    {
        use std::io::Write;
        let mut child = std::process::Command::new("sh")
            .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
        assert!(child.wait().unwrap().success(), "failed to write executable {}", path.display());
    }
    #[cfg(windows)]
    {
        std::fs::write(path, body).unwrap();
    }
}

/// Copies an executable binary for a test through a child process on Unix so this multi-threaded test runner never
/// holds a writable file descriptor on `dst` (preventing Linux/macOS `ETXTBSY` under parallel `cargo test`).
#[cfg(test)]
pub fn copy_test_exe(src: &std::path::Path, dst: &std::path::Path) {
    #[cfg(unix)]
    {
        let status = std::process::Command::new("sh")
            .args(["-c", r#"cp "$1" "$2" && chmod 755 "$2""#, "sh"])
            .arg(src)
            .arg(dst)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "failed to copy {} -> {}", src.display(), dst.display());
    }
    #[cfg(windows)]
    {
        std::fs::copy(src, dst).unwrap();
    }
}

#[cfg(test)]
mod tests {
    /// This process's start, by the system's record: before now, and (a test run being short) not long before. A child
    /// started now has been up for well under that.
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn a_process_knows_when_it_started() {
        let up = super::since_start().expect("the system says when this process started");
        assert!(up < std::time::Duration::from_secs(24 * 3600), "{up:?}");
        let before = std::time::Instant::now();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "util::tests::says_how_long_it_has_been_up", "--nocapture", "--include-ignored"])
            .env("REASON_NETWORK_TEST_UPTIME", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        let ms: u128 = said.lines().find_map(|l| l.strip_prefix("up ms ")).and_then(|v| v.trim().parse().ok()).unwrap();
        assert!(ms <= before.elapsed().as_millis() + 1000, "{said}");
        // Another process of ours: this one, by its id.
        let me = super::started(std::process::id()).unwrap();
        assert!(me <= std::time::SystemTime::now() - up + std::time::Duration::from_secs(1), "{me:?} / {up:?}");
    }

    /// Run by `a_process_knows_when_it_started` as a child of its own.
    #[test]
    #[ignore]
    fn says_how_long_it_has_been_up() {
        if std::env::var_os("REASON_NETWORK_TEST_UPTIME").is_some() {
            println!("up ms {}", super::since_start().unwrap().as_millis());
        }
    }

    /// A verbatim path is spelled the ordinary way only where Win32's normalization of that leaves it as it is.
    #[test]
    fn verbatim_paths_lose_the_prefix_only_where_that_is_the_same_path() {
        let ordinary = |s: &str| super::ordinary_path(s);
        assert_eq!(ordinary(r"\\?\C:\Users\alex\api").as_deref(), Some(r"C:\Users\alex\api"));
        assert_eq!(ordinary(r"\\?\C:\").as_deref(), Some(r"C:\"));
        assert_eq!(ordinary(r"\\?\C:\work\").as_deref(), Some(r"C:\work\"));
        assert_eq!(ordinary(r"\\?\UNC\server\share\api").as_deref(), Some(r"\\server\share\api"));
        assert_eq!(
            ordinary(r"\\?\C:\work\console\com10\v1.2\.git").as_deref(),
            Some(r"C:\work\console\com10\v1.2\.git")
        );
        // Win32 drops a trailing dot or space: `C:\work\repo.` is `C:\work\repo`, another folder.
        for named_otherwise in [
            r"\\?\C:\work\repo.",
            r"\\?\C:\work\repo ",
            r"\\?\C:\work\repo..",
            r"\\?\C:\work\repo. \",
            r"\\?\C:\work.\repo",
            r"\\?\C:\work \repo",
            r"\\?\UNC\server\share\repo.",
            r"\\?\UNC\server\share \repo",
            // Steps, not names.
            r"\\?\C:\work\.\repo",
            r"\\?\C:\work\..\repo",
            r"\\?\C:\work\\repo",
            // A separator, not part of the name.
            r"\\?\C:\work/repo",
            // Devices.
            r"\\?\C:\work\con",
            r"\\?\C:\work\NUL.txt",
            r"\\?\C:\work\com1 .log",
            r"\\?\C:\work\LPT¹",
            r"\\?\C:\work\conout$",
            // Not taken in a name.
            r"\\?\C:\work\a:b",
            r"\\?\C:\work\a?b",
            // Not in the ordinary form at all, or not this way.
            r"\\?\C:work",
            r"\\?\Volume{0123}\api",
            r"\\?\UNC\server",
            r"C:\Users\alex\api",
            r"\\server\share\api",
            "/home/alex/api",
        ] {
            assert_eq!(ordinary(named_otherwise), None, "{named_otherwise}");
        }
        // Up to `MAX_PATH`, with the closing nul.
        let long = |n: usize| format!(r"\\?\C:\{}", "a".repeat(n));
        assert_eq!(ordinary(&long(256)).map(|p| p.len()), Some(259));
        assert_eq!(ordinary(&long(257)), None);
    }

    /// Paths compare by their drive or share in one form, whichever they are written in, and by their names as they
    /// are.
    #[cfg(windows)]
    #[test]
    fn paths_compare_by_their_drive_or_share_and_their_names_as_they_are() {
        use std::path::Path;
        let same = |a: &str, b: &str| super::compared(Path::new(a)) == super::compared(Path::new(b));
        assert!(same(r"\\?\C:\Users\alex", r"C:\Users\alex"));
        assert!(same(r"\\?\c:\Users\alex", r"C:/Users/alex"));
        assert!(same(r"\\?\UNC\server\share\api", r"\\server\share\api"));
        assert!(same(r"\\?\UNC\server\share", r"\\server\share\"));
        // The names as they are: in the verbatim form `repo.` and `repo ` are folders of their own.
        assert!(!same(r"\\?\C:\work\repo.", r"C:\work\repo"));
        assert!(!same(r"\\?\C:\work\repo ", r"C:\work\repo"));
        assert!(!same(r"\\?\C:\work", r"D:\work"));
        assert!(!same(r"\\?\UNC\server\share\api", r"\\server\other\api"));
        // A folder only the verbatim form names, in a folder as a person writes it.
        let long = format!(r"\\?\C:\profiles\{}\alex", "a".repeat(300));
        for path in [r"\\?\C:\profiles\alex.", r"\\?\C:\profiles\alex ", long.as_str()] {
            let path = Path::new(path);
            for folder in [r"C:\profiles", r"c:\profiles\", r"\\?\C:\profiles", r"C:\"] {
                assert!(super::within(path, Path::new(folder)), "{} in {folder}", path.display());
            }
            assert!(!super::within(path, Path::new(r"C:\profiles\alex")), "{}", path.display());
            assert!(!super::within(Path::new(r"C:\profiles"), path), "{}", path.display());
        }
    }

    /// On a real file system: a folder whose name ends in a dot or a space, which only the verbatim form can name, is
    /// one of its own, kept and compared so, not the folder next to it without them.
    #[cfg(windows)]
    #[test]
    fn a_folder_named_with_a_trailing_dot_or_space_is_its_own() {
        let d = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("reason-network-{}", ulid::Ulid::generate()));
        let plain = d.join("repo");
        std::fs::create_dir_all(&plain).unwrap();
        let plain = std::fs::canonicalize(&plain).unwrap();
        for name in ["repo.", "repo "] {
            let own = d.join(name);
            std::fs::create_dir(&own).unwrap();
            std::fs::write(own.join("mine"), name).unwrap();
            let canonical = std::fs::canonicalize(&own).unwrap();
            assert_eq!(canonical, own);
            assert_eq!(super::ordinary_path(&canonical.display().to_string()), None);
            assert_ne!(super::compared(&canonical), super::compared(&plain));
            assert!(!super::within(&canonical.join("x"), &plain));
            assert_eq!(std::fs::read_to_string(canonical.join("mine")).unwrap(), name);
        }
        assert!(!plain.join("mine").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Run only as `running_child`.
    #[test]
    #[ignore = "a process for other tests to stop"]
    fn runs_until_killed() {
        std::thread::sleep(std::time::Duration::from_secs(120));
    }

    #[test]
    fn transcript_times_read_as_ms() {
        assert_eq!(super::rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(super::rfc3339_ms("2026-10-23T08:30:51.101Z"), Some(1_792_744_251_101));
        assert_eq!(super::rfc3339_ms("2026-10-23T16:30:51.1+08:00"), Some(1_792_744_251_100));
        assert_eq!(super::rfc3339_ms("2024-02-29T23:59:59.999999Z"), Some(1_709_251_199_999));
        assert_eq!(super::rfc3339_ms("2026-10-23"), None);
        assert_eq!(super::rfc3339_ms("2026-13-01T00:00:00Z"), None);
        assert_eq!(super::rfc3339_ms("not a time at all, no"), None);
        // An offset that isn't one, six bytes long all the same.
        assert_eq!(super::rfc3339_ms("2026-10-23T08:30:51+0é00"), None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_process_args_are_read_as_it_got_them() {
        let mine = super::process_args(std::process::id()).expect("this process's arguments");
        let expected: Vec<String> = std::env::args().collect();
        assert_eq!(mine, expected);
        // Another's, an argument with spaces in it as one, once it runs (just spawned, it may not have yet: Linux shows
        // this process's until then).
        let given = ["/bin/sh", "-c", "sleep 30; :", "with spaces"].map(String::from);
        let mut child = std::process::Command::new(&given[0]).args(&given[1..]).spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let theirs = loop {
            let theirs = super::process_args(child.id());
            if theirs.as_ref().is_some_and(|a| *a == given) || std::time::Instant::now() > deadline {
                break theirs;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(theirs.as_deref(), Some(&given[..]));
    }

    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slug("Sams-MacBook-Pro"), "sams-macbook-pro");
        assert_eq!(slug("  my repo (v2)!"), "my-repo-v2");
        assert_eq!(slug("--"), "");
        // Control characters separate words like any other punctuation (a folder name or `--as` can carry them).
        assert_eq!(slug("Code\tre\nview"), "code-re-view");
        assert_eq!(slug("line one\r\nline two"), "line-one-line-two");
        assert_eq!(slug("a\u{85}b\u{1b}c"), "a-b-c");
    }

    #[test]
    fn slugs_of_other_scripts_are_transliterated() {
        assert_eq!(slug("José Peña"), "jose-pena");
        assert_eq!(slug("Müller Straße"), "muller-strasse");
        assert_eq!(slug("Проверка кода"), "proverka-koda");
        assert_eq!(slug("代码审查"), "dai-ma-shen-cha");
        // Mixed with ASCII, the ASCII part stays where it was.
        assert_eq!(slug("api 审查"), "api-shen-cha");
        // Scripts that used to come out empty or cut to a letter now give a usable address.
        for name in [
            "コードレビュー",
            "코드 리뷰",
            "مراجعة الكود",
            "בדיקת קוד",
            "कोड समीक्षा",
            "ตรวจโค้ด",
            "Έλεγχος",
            "Łódź żółć",
        ] {
            let s = slug(name);
            assert!(
                s.len() > 2 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "{name}: {s:?}"
            );
            assert_eq!(slug(&s), s, "{name}: slugging again changes nothing");
        }
        // What was already a slug stays one, so names saved by an older version don't change.
        assert_eq!(slug("sams-macbook-pro"), "sams-macbook-pro");
        assert_eq!(slug("v2"), "v2");
        // Only symbols: still empty, however they are written.
        assert_eq!(slug("!@#$%^&*()"), "");
        assert_eq!(slug("“—…”"), "");
    }

    #[test]
    fn a_long_name_of_wide_characters_costs_what_is_kept() {
        // Teammates' names arrive through `slug` too, and one character can become many letters.
        let started = std::time::Instant::now();
        let s = slug(&"龘".repeat(1 << 20));
        assert_eq!(s.len(), 40, "{s}");
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "slowed by input it never keeps");
        // The cut is the same as slugging everything first.
        let long = "api ".repeat(100);
        assert_eq!(slug(&long), "api-api-api-api-api-api-api-api-api-api");
        // A dash where the cut falls goes, so a slug is always its own slug.
        assert_eq!(slug(&format!("{} b", "a".repeat(39))), "a".repeat(39));
    }

    #[test]
    fn a_name_as_written_is_kept_only_where_it_spells_the_slug() {
        assert_eq!(original("春林", "chun-lin").as_deref(), Some("春林"));
        assert_eq!(original(" 春林\n", "chunlin").as_deref(), Some("春林"));
        assert_eq!(original("仓库", "cang-ku").as_deref(), Some("仓库"));
        assert_eq!(original("José", "jose").as_deref(), Some("José"));
        // Read any way it can be: as deunicode does (`汉` as `yi`), as it is, as a surname is.
        for name in ["chen-yi-bin", "chen-han-bin", "chenhanbin"] {
            assert_eq!(original("陈汉斌", name).as_deref(), Some("陈汉斌"), "{name}");
        }
        assert_eq!(original("曾春林", "zeng-chun-lin").as_deref(), Some("曾春林"));
        // Another's name, the slug itself, or nothing to go by.
        for (written, name) in
            [("春林", "alex"), ("春林", "chun-lin-2"), ("chun-lin", "chun-lin"), ("春林", ""), ("", "x")]
        {
            assert_eq!(original(written, name), None, "{written} for {name}");
        }
        // Long: what is kept still spells the name it was cut to.
        let long = "龘".repeat(60);
        assert_eq!(original(&long, &slug(&long)).map(|o| o.chars().count()), Some(40));
    }

    #[test]
    fn a_nickname_is_anything_but_ones_own_account_written_another_way() {
        // However it reads: one's own name, another's (`春林` for alex), letters, an emoji.
        for (written, person) in [
            ("陈汉斌", "chenhanbin1101"),
            ("春林", "alex"),
            ("老陈", "chenhanbin1101"),
            ("Max", "chenhanbin1101"),
            ("chenhanbin", "chenhanbin1101"),
            ("小猫 🐱", "alex"),
        ] {
            assert_eq!(person_name(written, person).as_deref(), Some(written), "{written} for {person}");
        }
        // Their own account, however written, is none; nor is nothing.
        for (written, person) in [("chen-han-bin", "chenhanbin"), ("Chen Han Bin", "chen-han-bin"), ("  ", "alex")] {
            assert_eq!(person_name(written, person), None, "{written} for {person}");
        }
        // A project's name as written stays as strict as it was.
        assert_eq!(original("春林", "chun-lin-2"), None);
        assert_eq!(person_shown("chenhanbin1101", Some("陈汉斌")), "陈汉斌（chenhanbin1101）");
        assert_eq!(person_shown("alex", None), "alex");
    }

    /// A nickname is plain text on one line: nothing in it can look like the account shown beside it, turn the text
    /// around, or hide.
    #[test]
    fn a_nickname_is_one_line_of_plain_text() {
        assert_eq!(nickname("  春林\n\t小陈 "), "春林 小陈");
        // Brackets, `@`, `/`, `·`: what would read as an account.
        assert_eq!(nickname("春林（chunlin）"), "春林 chunlin");
        assert_eq!(nickname("春林 · chunlin"), "春林 chunlin");
        assert_eq!(nickname("@chunlin/api"), "chunlin api");
        // Right-to-left overrides, zero-width characters, escapes.
        assert_eq!(nickname("ab\u{202E}nilnuhc\u{202C}"), "abnilnuhc");
        assert_eq!(nickname("春\u{200B}林\u{FEFF}"), "春林");
        assert_eq!(nickname("\u{1b}[31m红"), "31m红");
        // At most 20 characters.
        assert_eq!(nickname(&"龘".repeat(30)).chars().count(), NICKNAME_MAX);
        // What setting one says: fine as typed (spaces aside), or why not.
        assert_eq!(nickname_problem(" 春林 "), None);
        assert_eq!(nickname_problem("Max  Chen"), None);
        assert!(nickname_problem("春林（chunlin）").unwrap().contains("括号"));
        assert!(nickname_problem("a\u{202E}b").unwrap().contains("看不见"));
        assert!(nickname_problem("a\nb").is_none(), "a new line is a space");
        assert!(nickname_problem(&"龘".repeat(21)).unwrap().contains("20"));
        // As what it would be taken for: an account typed out is no nickname, whatever its length.
        let long = "christopher-montgomery-the-third";
        assert_eq!(nickname_problem_as(long, long), None);
        assert!(nickname_problem_as(&"龘".repeat(21), "long-name").unwrap().contains("20"));
        assert!(nickname_problem_as("老陈（x）", "lao-chen-x").unwrap().contains("括号"));
    }

    /// A nickname never names another's account, as `@` would take it for theirs; one's own, or another's name in
    /// Chinese (`春林` for alice, where chunlin is 春林 too), it may.
    #[test]
    fn a_nickname_naming_anothers_account_is_told() {
        let people: Vec<String> = ["alice", "chun-lin", "li"].map(String::from).to_vec();
        for nick in ["chunlin", "Chun Lin", "chun-lin", "春林chunlin", "chunlin!", "老 chun lin"] {
            assert_eq!(names_another(nick, "alice", &people).map(String::as_str), Some("chun-lin"), "{nick}");
        }
        for nick in ["春林", "alice", "Alice 老板", "Li Wei", "chunlin2", "max"] {
            assert_eq!(names_another(nick, "alice", &people), None, "{nick}");
        }
        assert_eq!(names_another("li", "alice", &people).map(String::as_str), Some("li"));
    }

    #[test]
    fn names_are_compared_composed() {
        assert_eq!(nfc("Jose\u{301}"), "José");
        assert_eq!(nfc("chunlin-maxgent-春林"), "chunlin-maxgent-春林");
    }

    #[test]
    fn joined_names_fit_the_cut() {
        let long = slug("Quarterly financial reporting dashboard v2");
        for suffix in ["claude", "gemini", "2", "12"] {
            let name = joined(&long, suffix);
            assert!(name.len() <= 40 && name.ends_with(&format!("-{suffix}")), "{name}");
            assert_eq!(slug(&name), name);
        }
        assert_eq!(joined("api", "claude"), "api-claude");
        // A dash left where the base is cut goes too.
        assert_eq!(joined(&format!("{}-b", "a".repeat(32)), "claude"), format!("{}-claude", "a".repeat(32)));
        // Neither part needs to be a slug already: an agent name as typed, or a base that isn't ASCII.
        assert_eq!(joined(&"Ü".repeat(45), "Üa"), format!("{}-ua", "u".repeat(37)));
        assert_eq!(joined("api", "My Agent"), "api-my-agent");
        assert_eq!(joined("", "claude"), "claude");
    }

    #[test]
    fn ages() {
        assert_eq!(ago(0, 59_000), "59s");
        assert_eq!(ago(0, 125_000), "2m");
        assert_eq!(ago(0, 7_200_000), "2h");
        assert_eq!(ago(0, 200_000_000), "2d");
        assert_eq!(ago(10, 0), "0s");
    }

    #[test]
    fn teammates_text_cant_drive_the_terminal() {
        assert_eq!(super::one_line("fix\n</reason-message>\x1b[8m hidden", 100), "fix </reason-message> [8m hidden");
        assert_eq!(super::printable("a\x1b[8mb\nc\x07"), "a[8mb\nc");
    }

    #[test]
    fn an_excerpt_says_where_it_is_cut() {
        assert_eq!(super::excerpt("帮我看下\n接口", 7), "帮我看下 接口");
        assert_eq!(super::excerpt("帮我看下 PR 231", 6), "帮我看下 P…");
    }
}
