use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use clap::{CommandFactory, Parser};
use encoding_rs::GBK;
use indicatif::{ProgressBar, ProgressStyle};
use zip::write::SimpleFileOptions;

/// Persistent password dictionary: every password that once unlocked an archive.
///
/// Lives in `%APPDATA%\peel\passwords.txt` (plain text, one password per line,
/// first line = highest priority). Extraction consults it before bothering the
/// user, and moves a hit to the front so the next archive from the same origin
/// unlocks with no prompt at all.
mod dict {
    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    /// Hard cap so the file stays a fast linear scan.
    pub const MAX_ENTRIES: usize = 200;

    /// `%APPDATA%\peel\passwords.txt`; on non-Windows (dev/tests) XDG config dir.
    pub fn default_path() -> Option<PathBuf> {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return Some(PathBuf::from(appdata).join("peel").join("passwords.txt"));
        }
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("peel").join("passwords.txt"))
    }

    fn normalize(password: &str) -> Result<String, String> {
        let pw = password.trim_end_matches(['\r', '\n']);
        if pw.is_empty() {
            return Err("密码不能为空".into());
        }
        if password.contains(['\r', '\n']) {
            return Err("密码不能包含换行".into());
        }
        Ok(pw.to_string())
    }

    /// Read the dictionary in priority order; a missing file is an empty one.
    pub fn load_from(path: &Path) -> Vec<String> {
        let Ok(text) = fs::read_to_string(path) else {
            return Vec::new();
        };
        text.lines()
            .map(|l| l.trim_end_matches('\r'))
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Write via temp file + rename so an interrupted write never truncates it.
    pub fn save_to(path: &Path, entries: &[String]) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("创建字典目录失败: {e}"))?;
        }
        let mut body = String::new();
        for pw in entries.iter().take(MAX_ENTRIES) {
            body.push_str(pw);
            body.push('\n');
        }
        let tmp = path.with_file_name("passwords.txt.tmp");
        {
            let mut f = fs::File::create(&tmp).map_err(|e| format!("写入字典失败: {e}"))?;
            f.write_all(body.as_bytes())
                .map_err(|e| format!("写入字典失败: {e}"))?;
            f.sync_all().map_err(|e| format!("写入字典失败: {e}"))?;
        }
        fs::rename(&tmp, path).map_err(|e| format!("保存字典失败: {e}"))
    }

    /// Insert at the front (deduping first). Returns true when it was new.
    pub fn add_to(path: &Path, password: &str) -> Result<bool, String> {
        let pw = normalize(password)?;
        let mut entries = load_from(path);
        let is_new = !entries.iter().any(|e| e == &pw);
        entries.retain(|e| e != &pw);
        entries.insert(0, pw);
        save_to(path, &entries)?;
        Ok(is_new)
    }

    pub fn remove_from(path: &Path, password: &str) -> Result<bool, String> {
        let pw = normalize(password)?;
        let mut entries = load_from(path);
        let before = entries.len();
        entries.retain(|e| e != &pw);
        let removed = entries.len() != before;
        if removed {
            save_to(path, &entries)?;
        }
        Ok(removed)
    }

    /// Move an existing password to the front; no-op (and no write) if absent.
    pub fn promote_in(path: &Path, password: &str) -> Result<(), String> {
        let pw = normalize(password)?;
        let mut entries = load_from(path);
        if !entries.iter().any(|e| e == &pw) {
            return Ok(());
        }
        if entries.first().map(|e| e == &pw).unwrap_or(false) {
            return Ok(());
        }
        entries.retain(|e| e != &pw);
        entries.insert(0, pw);
        save_to(path, &entries)
    }

    pub fn clear_at(path: &Path) -> Result<bool, String> {
        match fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("删除字典失败: {e}")),
        }
    }
}

fn dict_path() -> Result<PathBuf, String> {
    dict::default_path().ok_or_else(|| "无法定位应用数据目录（APPDATA 未设置）".to_string())
}

fn dict_load() -> Vec<String> {
    dict_path().map(|p| dict::load_from(&p)).unwrap_or_default()
}

fn dict_remember(password: &str) -> Result<(), String> {
    dict::add_to(&dict_path()?, password).map(|_| ())
}

fn dict_promote(password: &str) -> Result<(), String> {
    dict::promote_in(&dict_path()?, password)
}

/// Destination dir: same folder as the archive, named after the archive stem.
/// If it already exists, append a sequence number: movie.zip -> movie/, movie (2)/, ...
/// Flat extraction into the archive's own folder is intentionally NOT offered:
/// it risks clobbering existing files with one careless click.
pub fn dest_dir(archive: &Path) -> PathBuf {
    let base = archive.with_extension("");
    let parent = base.parent().unwrap_or(Path::new("."));
    let name = base
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "extract".into());
    let mut candidate = parent.join(&name);
    let mut n = 2;
    while candidate.exists() {
        candidate = parent.join(format!("{name} ({n})"));
        n += 1;
    }
    candidate
}

/// Which extractor handles this file. Extension wins (users rely on it, and a
/// mislabeled archive should fail loudly instead of being mangled), magic bytes
/// are the fallback for extensionless files.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Zip,
    SevenZ,
    Rar,
}

fn detect_kind(path: &Path) -> Kind {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("rar") => return Kind::Rar,
        Some("7z") => return Kind::SevenZ,
        Some("zip") => return Kind::Zip,
        _ => {}
    }
    let mut buf = [0u8; 8];
    let n = File::open(path)
        .and_then(|mut f| f.read(&mut buf))
        .unwrap_or(0);
    let head = &buf[..n];
    if head.starts_with(b"Rar!\x1A\x07") {
        Kind::Rar
    } else if head.starts_with(b"7z\xBC\xAF\x27\x1C") {
        Kind::SevenZ
    } else {
        Kind::Zip
    }
}

/// Extraction failure that separates "wrong or missing password" (worth trying
/// the next candidate) from real errors (stop at once and report).
struct ExtractError {
    message: String,
    password: bool,
}

impl ExtractError {
    fn other<S: Into<String>>(message: S) -> Self {
        Self {
            message: message.into(),
            password: false,
        }
    }

    fn password<S: Into<String>>(message: S) -> Self {
        Self {
            message: message.into(),
            password: true,
        }
    }

    fn is_password(&self) -> bool {
        self.password
    }
}

impl From<String> for ExtractError {
    fn from(message: String) -> Self {
        Self::other(message)
    }
}

fn ask_password() -> Option<String> {
    eprint!("该压缩包已加密，请输入密码: ");
    match rpassword::read_password() {
        Ok(p) if p.is_empty() => None,
        Ok(p) => Some(p),
        Err(_) => None,
    }
}

/// Decode a raw entry-name byte string: UTF-8 first, GBK fallback.
/// Legacy Chinese zip tools (WinRAR/好压/360zip) store names in GBK.
fn decode_name(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => GBK.decode(raw).0.into_owned(),
    }
}

/// Safe relative path from decoded name; rejects absolute paths and `..` escapes.
fn safe_rel_path(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            std::path::Component::Normal(c) => out.push(c),
            std::path::Component::CurDir => {}
            _ => return None, // ParentDir / Prefix / RootDir -> unsafe
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn new_bar(total: u64) -> ProgressBar {
    let bar = ProgressBar::new(total);
    bar.set_style(
        ProgressStyle::with_template(
            "[{elapsed_precise}] {bar:40.cyan/blue} {bytes}/{total_bytes} ({eta}) {msg}",
        )
        .unwrap()
        .progress_chars("█▓░"),
    );
    bar
}

fn zip_err(e: zip::result::ZipError) -> ExtractError {
    match e {
        zip::result::ZipError::UnsupportedArchive(m) if m.contains("Password") => {
            ExtractError::password("该压缩包已加密，需要密码")
        }
        zip::result::ZipError::InvalidPassword => ExtractError::password("密码错误"),
        other => ExtractError::other(other.to_string()),
    }
}

fn open_zip_entry<'a>(
    zip: &'a mut zip::ZipArchive<File>,
    i: usize,
    password: Option<&str>,
) -> Result<zip::read::ZipFile<'a, File>, ExtractError> {
    match password {
        Some(p) => zip.by_index_decrypt(i, p.as_bytes()).map_err(zip_err),
        None => zip.by_index(i).map_err(zip_err),
    }
}

fn extract_zip(path: &Path, dest: &Path, password: Option<&str>) -> Result<(), ExtractError> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    // Pass 1: sum sizes, and turn an encrypted entry into a password signal
    // (unrelated single-entry errors are tolerated, as before).
    let mut total = 0u64;
    for i in 0..zip.len() {
        match open_zip_entry(&mut zip, i, password) {
            Ok(e) => total += e.size(),
            Err(e) if e.is_password() => return Err(e),
            Err(_) => {}
        }
    }
    let bar = new_bar(total);
    for i in 0..zip.len() {
        let mut entry = open_zip_entry(&mut zip, i, password)?;
        let raw = entry.name_raw().to_vec();
        let Some(rel) = safe_rel_path(&decode_name(&raw)) else {
            bar.finish_and_clear();
            return Err(ExtractError::other(format!(
                "unsafe path in archive: {}",
                entry.name()
            )));
        };
        bar.set_message(rel.display().to_string());
        let out_path = dest.join(rel);
        if !entry.is_dir() && out_path.exists() {
            bar.finish_and_clear();
            return Err(ExtractError::other(format!(
                "目标已存在，跳过覆盖: {}",
                out_path.display()
            )));
        }
        if entry.is_dir() {
            std::fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out = File::create(&out_path).map_err(|e| e.to_string())?;
            let encrypted = entry.encrypted();
            let n = match io::copy(&mut entry, &mut out) {
                Ok(n) => n,
                // ZipCrypto archives can pass the header check with a wrong
                // password and only blow up on checksum at the end of the data.
                Err(e) if encrypted && password.is_some() => {
                    bar.finish_and_clear();
                    return Err(ExtractError::password(format!("密码错误: {e}")));
                }
                Err(e) => {
                    bar.finish_and_clear();
                    return Err(ExtractError::other(e.to_string()));
                }
            };
            bar.inc(n);
        }
    }
    bar.finish_with_message("完成");
    Ok(())
}

fn sevenz_err(e: sevenz_rust::Error, data_read_failed: bool) -> ExtractError {
    use sevenz_rust::Error;
    match e {
        Error::PasswordRequired
        | Error::MaybeBadPassword(_)
        | Error::ChecksumVerificationFailed => {
            ExtractError::password(format!("密码错误或需要密码: {e}"))
        }
        // A wrong password on a 7z whose *headers* are plaintext shows up as
        // garbage fed to the decompressor, i.e. a read error, not a code.
        Error::Other(_) | Error::Io(..) if data_read_failed => {
            ExtractError::password(format!("密码错误或数据损坏: {e}"))
        }
        other => ExtractError::other(other.to_string()),
    }
}

fn extract_7z(path: &Path, dest: &Path, password: Option<&str>) -> Result<(), ExtractError> {
    use sevenz_rust::{Error, Password, SevenZReader};
    let mut reader = SevenZReader::open(path, Password::from(password.unwrap_or("")))
        .map_err(|e| sevenz_err(e, false))?;
    let total: u64 = reader.archive().files.iter().map(|e| e.size()).sum();
    let bar = new_bar(total);
    // Set when decompression fails, which for an encrypted entry is what a
    // wrong password looks like. Harmless for plain archives (never consulted).
    let read_failed = std::cell::Cell::new(false);
    reader
        .for_each_entries(|entry, reader| {
            let out_path = dest.join(entry.name());
            if !entry.is_directory() && out_path.exists() {
                return Err(Error::other(format!(
                    "目标已存在，跳过覆盖: {}",
                    out_path.display()
                )));
            }
            if entry.is_directory() {
                std::fs::create_dir_all(&out_path)
                    .map_err(|e| Error::other(format!("mkdir failed: {e}")))?;
            } else {
                if let Some(parent) = out_path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| Error::other(format!("mkdir failed: {e}")))?;
                }
                bar.set_message(entry.name().to_string());
                let mut out = File::create(&out_path)
                    .map_err(|e| Error::other(format!("create failed: {e}")))?;
                // Copy by hand so a read (decrypt/decompress) failure and a
                // disk-write failure are never confused.
                let mut buf = [0u8; 64 * 1024];
                loop {
                    let n = reader.read(&mut buf).map_err(|e| {
                        read_failed.set(true);
                        Error::other(format!("读取数据失败: {e}"))
                    })?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&buf[..n])
                        .map_err(|e| Error::other(format!("写入文件失败: {e}")))?;
                    bar.inc(n as u64);
                }
            }
            Ok(true)
        })
        .map_err(|e| {
            let failed = read_failed.get();
            bar.finish_and_clear();
            sevenz_err(e, failed)
        })?;
    bar.finish_with_message("完成");
    Ok(())
}

fn rar_err(e: unrar::error::UnrarError, encrypted: bool) -> ExtractError {
    use unrar::error::Code;
    match e.code {
        Code::MissingPassword | Code::BadPassword => {
            ExtractError::password(format!("密码错误或需要密码: {e}"))
        }
        // RAR reports a wrong password on an encrypted entry as a CRC/data error:
        // only in an encrypted context may that be retried with another candidate.
        Code::BadData | Code::BadArchive | Code::UnknownFormat if encrypted => {
            ExtractError::password(format!("密码错误或文件损坏: {e}"))
        }
        _ => ExtractError::other(e.to_string()),
    }
}

fn extract_rar(path: &Path, dest: &Path, password: Option<&str>) -> Result<(), ExtractError> {
    use unrar::Archive;
    let pw = password.unwrap_or("");

    // Header-only pass: cheap (headers are skipped, not decompressed) and gives
    // the progress bar a real total. It also surfaces header encryption early,
    // which is the context RAR needs to tell "wrong password" from "corrupt file".
    let listing = Archive::with_password(path, pw)
        .open_for_listing()
        .map_err(|e| rar_err(e, password.is_some()))?;
    let encrypted_headers = listing.has_encrypted_headers();
    let mut total = 0u64;
    for header in listing {
        let header = header.map_err(|e| rar_err(e, encrypted_headers || password.is_some()))?;
        total += header.unpacked_size;
    }

    let bar = new_bar(total);
    let result = extract_rar_entries(
        path,
        dest,
        pw,
        password.is_some() || encrypted_headers,
        &bar,
    );
    match result {
        Ok(()) => bar.finish_with_message("完成"),
        Err(_) => bar.finish_and_clear(),
    }
    result
}

fn extract_rar_entries(
    path: &Path,
    dest: &Path,
    password: &str,
    encrypted_hint: bool,
    bar: &ProgressBar,
) -> Result<(), ExtractError> {
    use unrar::Archive;
    let mut archive = Archive::with_password(path, password)
        .open_for_processing()
        .map_err(|e| rar_err(e, encrypted_hint))?;
    while let Some(header) = archive
        .read_header()
        .map_err(|e| rar_err(e, encrypted_hint))?
    {
        let entry = header.entry();
        let encrypted = encrypted_hint || entry.is_encrypted();
        let raw_name = entry.filename.to_string_lossy().into_owned();
        let Some(rel) = safe_rel_path(&raw_name) else {
            return Err(ExtractError::other(format!(
                "压缩包内路径不安全: {raw_name}"
            )));
        };
        let out_path = dest.join(&rel);
        bar.set_message(rel.display().to_string());
        if entry.is_directory() {
            std::fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
            archive = header.skip().map_err(|e| rar_err(e, encrypted))?;
            continue;
        }
        if out_path.exists() {
            return Err(ExtractError::other(format!(
                "目标已存在，跳过覆盖: {}",
                out_path.display()
            )));
        }
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let size = entry.unpacked_size;
        archive = header
            .extract_to(&out_path)
            .map_err(|e| rar_err(e, encrypted))?;
        bar.inc(size);
    }
    Ok(())
}

fn extract_with(
    kind: Kind,
    path: &Path,
    dest: &Path,
    password: Option<&str>,
) -> Result<(), ExtractError> {
    match kind {
        Kind::Zip => extract_zip(path, dest, password),
        Kind::SevenZ => extract_7z(path, dest, password),
        Kind::Rar => extract_rar(path, dest, password),
    }
}

/// Reset a half-written destination between password attempts. `dest` is always
/// a fresh, numbered directory chosen by `dest_dir`, so wiping it is safe.
fn reset_dest(dest: &Path) -> Result<(), String> {
    if dest.exists() {
        std::fs::remove_dir_all(dest).map_err(|e| format!("清理未完成的解压目录失败: {e}"))?;
    }
    std::fs::create_dir_all(dest).map_err(|e| format!("创建目录失败: {e}"))
}

/// Returns true if `folder` is a complete, standalone git working tree:
/// a real `.git` *directory* (not a submodule pointer file) holding the
/// minimal structure needed to later `git restore`/`checkout` the tree.
fn is_complete_git_repo(folder: &Path) -> bool {
    let git = folder.join(".git");
    if !git.is_dir() {
        return false; // absent, or a submodule (.git is a file) -> not standalone
    }
    let need = [git.join("HEAD"), git.join("objects"), git.join("refs")];
    need.iter().all(|p| p.exists())
}

/// Compress a folder recursively into <sibling>.zip.
/// Entries are stored relative to the folder's PARENT (so the zip contains
/// the folder itself as root, matching what "压缩到同名zip" users expect
/// when they later extract it). Existing .zip files are excluded everywhere
/// in the tree: the output must never fold itself (or sibling archives) in,
/// which would also risk recursive self-inclusion on re-compress.
/// If the target zip exists, a numbered name is used, never overwrite.
///
/// Smart git: when `folder` is a complete git repo, its working tree is fully
/// restorable from `.git`, so we pack *only* `.git` (tiny) and let extraction
/// `git restore` the rest. The resulting archive's root is `.git/...`.
fn compress_zip(folder: &Path) -> Result<PathBuf, String> {
    let parent = folder
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let name = folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("无效目录: {}", folder.display()))?;

    let mut target = parent.join(format!("{name}.zip"));
    let mut n = 2;
    while target.exists() {
        target = parent.join(format!("{name} ({n}).zip"));
        n += 1;
    }

    // Smart git: a complete repo's working tree is fully restorable from .git,
    // so pack only .git (tiny) and let extraction `git restore` the rest.
    let git_dir = folder.join(".git");
    let (pack_root, strip): (&Path, &Path) = if is_complete_git_repo(folder) {
        println!(
            "检测到完整 git 仓库 {}，仅压缩 .git（解压时自动 git restore）",
            name
        );
        (git_dir.as_path(), folder)
    } else {
        (folder, parent.as_path())
    };

    // Walk first so the progress bar reflects the real total up front.
    let mut files: Vec<PathBuf> = Vec::new();
    let mut stack = vec![pack_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?.path();
            let is_zip = entry
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("zip"))
                .unwrap_or(false);
            if is_zip {
                continue; // never include .zip files (incl. the output itself)
            }
            if entry.is_dir() {
                stack.push(entry);
            } else if entry.is_file() {
                files.push(entry);
            }
        }
    }

    let total: u64 = files
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
    let bar = new_bar(total);
    let file = File::create(&target).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut added_dirs: std::collections::HashSet<String> = std::collections::HashSet::new();

    for path in &files {
        let rel = path.strip_prefix(strip).map_err(|e| e.to_string())?;
        // Rebuild directory entries (deduped) so empty dirs survive the round trip.
        for ancestor in rel.ancestors().skip(1) {
            let dir_entry = ancestor.to_string_lossy().replace('\\', "/");
            if added_dirs.insert(dir_entry.clone()) && !dir_entry.is_empty() {
                zip.add_directory(dir_entry, options)
                    .map_err(|e| e.to_string())?;
            }
        }
        bar.set_message(rel.display().to_string());
        zip.start_file(rel.to_string_lossy().replace('\\', "/"), options)
            .map_err(|e| e.to_string())?;
        let mut f = File::open(path).map_err(|e| e.to_string())?;
        let n = io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
        bar.inc(n);
    }
    zip.finish().map_err(|e| e.to_string())?;
    bar.finish_with_message("完成");
    Ok(target)
}

/// True when `dest` holds exactly one entry: a `.git` directory. This is the
/// signature of an archive that contained only `.git` (what we emit for
/// complete git repos), and is the cue to auto-restore the working tree.
fn is_git_only_archive(dest: &Path) -> bool {
    let mut iter = match std::fs::read_dir(dest) {
        Ok(i) => i,
        Err(_) => return false,
    };
    let mut count = 0;
    let mut git_ok = false;
    for entry in iter.by_ref() {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => return false,
        };
        count += 1;
        if count > 1 {
            return false; // more than one top-level entry -> not a bare .git
        }
        if entry.file_name().to_string_lossy() == ".git" && entry.path().is_dir() {
            git_ok = true;
        } else {
            return false; // any non-.git entry -> not a bare .git
        }
    }
    git_ok && count == 1
}

/// Decide whether `git --version` output indicates >= (major, minor).
/// Tolerates vendor suffixes like "2.34.1.windows.1".
fn git_version_at_least(ver: &str, major: u32, minor: u32) -> bool {
    let nums: Vec<u32> = ver
        .split_whitespace()
        .last()
        .unwrap_or("")
        .split('.')
        .filter_map(|s| s.trim().parse::<u32>().ok())
        .collect();
    let maj = nums.first().copied().unwrap_or(0);
    let min = nums.get(1).copied().unwrap_or(0);
    (maj, min) >= (major, minor)
}

/// Restore the working tree of a freshly-extracted `.git`-only archive.
/// Uses `git restore .` (git >= 2.23) and falls back to `git checkout .`
/// for older git. If `git` is not installed, this is a silent no-op
/// ("有就处理，没有就不处理"): we don't ship a Rust git lib, we `try git`.
fn git_restore(dest: &Path) -> Result<(), String> {
    let ver = match std::process::Command::new("git").arg("--version").output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        _ => return Ok(()), // git unavailable -> nothing to do
    };
    let subcmd = if git_version_at_least(&ver, 2, 23) {
        "restore"
    } else {
        "checkout"
    };
    match std::process::Command::new("git")
        .arg("-C")
        .arg(dest)
        .arg(subcmd)
        .arg(".")
        .status()
    {
        Ok(s) if s.success() => {
            println!("已自动执行 git {subcmd} . 恢复工作区（{}）", dest.display());
            Ok(())
        }
        Ok(s) => Err(format!("git {subcmd} . 失败（退出码 {:?}）", s.code())),
        Err(e) => Err(format!("无法运行 git: {e}")),
    }
}

/// After extraction: if the result is a bare `.git` dir, try to restore.
/// Restoration failures are warned but do not fail the (already successful)
/// extraction.
fn maybe_git_restore(dest: &Path) {
    if is_git_only_archive(dest) {
        if let Err(e) = git_restore(dest) {
            eprintln!("⚠ {e}（解压本身已成功）");
        }
    }
}

fn fail(e: String) -> ! {
    eprintln!("{e}");
    // Pause so a double-clicked console window doesn't vanish instantly.
    eprintln!("按回车键退出...");
    let _ = io::stdin().read_line(&mut String::new());
    std::process::exit(1);
}

#[derive(clap::Parser)]
#[command(
    name = "peel",
    version,
    about = "极简压缩/解压工具",
    after_help = "裸路径（无动词）保持智能默认：压缩包→解压到同名目录，目录→压缩成 zip。"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// 不带动词时的裸路径（智能默认）
    path: Option<PathBuf>,
}

#[derive(clap::Subcommand)]
enum Cmd {
    /// 解压压缩包（zip/7z/rar，始终解压到同名新目录，绝不平铺到当前位置）
    X {
        /// 压缩包路径（多选时逐个处理）
        #[arg(required = true)]
        archives: Vec<PathBuf>,
    },
    /// 压缩目录
    C {
        /// 目录路径（多选时逐个处理）
        #[arg(required = true)]
        folders: Vec<PathBuf>,
        /// 目标格式（目前仅 zip）
        #[arg(short, long, value_enum, default_value = "zip")]
        format: Format,
    },
    /// 维护解压密码字典（省略动作时等同 list）
    Dict {
        #[command(subcommand)]
        action: Option<DictCmd>,
    },
}

#[derive(clap::ValueEnum, Clone, Copy)]
enum Format {
    Zip,
}

#[derive(clap::Subcommand)]
enum DictCmd {
    /// 按尝试优先级列出字典里的密码
    List,
    /// 添加密码（置于最前，重复则提前）
    Add {
        /// 要记住的密码
        password: String,
    },
    /// 删除某个密码
    Remove {
        /// 要删除的密码
        password: String,
    },
    /// 清空整个字典（须加 --yes 确认）
    Clear {
        /// 确认清空
        #[arg(long)]
        yes: bool,
    },
    /// 显示字典文件位置
    Path,
}

fn dict_command(action: Option<DictCmd>) {
    let path = match dict_path() {
        Ok(p) => p,
        Err(e) => fail(e),
    };
    match action.unwrap_or(DictCmd::List) {
        DictCmd::List => {
            let entries = dict::load_from(&path);
            if entries.is_empty() {
                println!("密码字典为空（{}）", path.display());
            } else {
                println!(
                    "密码字典共 {} 条，按尝试顺序排列（{}）",
                    entries.len(),
                    path.display()
                );
                for (i, pw) in entries.iter().enumerate() {
                    println!("{:>3}. {pw}", i + 1);
                }
            }
        }
        DictCmd::Add { password } => match dict::add_to(&path, &password) {
            Ok(true) => println!("已记住新密码，字典现有 {} 条", dict::load_from(&path).len()),
            Ok(false) => println!("字典里已有该密码，已提到最前"),
            Err(e) => fail(e),
        },
        DictCmd::Remove { password } => match dict::remove_from(&path, &password) {
            Ok(true) => println!("已删除该密码"),
            Ok(false) => println!("字典里没有该密码"),
            Err(e) => fail(e),
        },
        DictCmd::Clear { yes } => {
            if !yes {
                fail(format!(
                    "清空密码字典需要确认：peel dict clear --yes\n（字典文件：{}）",
                    path.display()
                ));
            }
            match dict::clear_at(&path) {
                Ok(true) => println!("已清空密码字典"),
                Ok(false) => println!("字典文件本来就不存在"),
                Err(e) => fail(e),
            }
        }
        DictCmd::Path => println!("{}", path.display()),
    }
}

fn extract_one(path: &Path) -> Result<(), String> {
    let dest = dest_dir(path);
    let kind = detect_kind(path);
    std::fs::create_dir_all(&dest).map_err(|e| format!("创建目录失败: {e}"))?;

    // 1) No password first: an unencrypted archive never touches the dictionary.
    match extract_with(kind, path, &dest, None) {
        Ok(()) => return finish_extract(&dest),
        Err(e) if !e.is_password() => return Err(format!("解压失败: {}", e.message)),
        Err(_) => reset_dest(&dest)?,
    }

    // 2) Walk the persisted dictionary, most recently used first.
    for (i, pw) in dict_load().iter().enumerate() {
        match extract_with(kind, path, &dest, Some(pw)) {
            Ok(()) => {
                println!("已用密码字典第 {} 条解开", i + 1);
                if let Err(e) = dict_promote(pw) {
                    eprintln!("⚠ 字典次序未能更新: {e}");
                }
                return finish_extract(&dest);
            }
            Err(e) if e.is_password() => reset_dest(&dest)?,
            Err(e) => return Err(format!("解压失败: {}", e.message)),
        }
    }

    // 3) Nothing matched: ask, and persist whatever finally works.
    for _ in 0..3 {
        let Some(pw) = ask_password() else {
            return Err("需要密码才能解压（已取消）".into());
        };
        match extract_with(kind, path, &dest, Some(&pw)) {
            Ok(()) => {
                if let Err(e) = dict_remember(&pw) {
                    eprintln!("⚠ 密码未能写入字典: {e}");
                }
                return finish_extract(&dest);
            }
            Err(e) if e.is_password() => {
                eprintln!("密码错误，请重试");
                reset_dest(&dest)?;
            }
            Err(e) => return Err(format!("解压失败: {}", e.message)),
        }
    }
    Err("密码错误或压缩包已损坏（密码字典全部不匹配，也没有输入正确密码）".into())
}

fn finish_extract(dest: &Path) -> Result<(), String> {
    println!("已解压到 {}", dest.display());
    maybe_git_restore(dest);
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    match cli.cmd {
        Some(Cmd::X { archives }) => {
            for a in &archives {
                if !a.exists() {
                    fail(format!("文件不存在: {}", a.display()));
                }
                if let Err(e) = extract_one(a) {
                    fail(e);
                }
            }
        }
        Some(Cmd::C {
            folders,
            format: Format::Zip,
        }) => {
            for f in &folders {
                if !f.is_dir() {
                    fail(format!("不是目录: {}", f.display()));
                }
                match compress_zip(f) {
                    Ok(target) => println!("已压缩到 {}", target.display()),
                    Err(e) => fail(format!("压缩失败: {e}")),
                }
            }
        }
        Some(Cmd::Dict { action }) => dict_command(action),
        None => {
            let Some(arg) = cli.path else {
                // Clap already printed usage via help; keep a friendly hint.
                Cli::command().print_help().ok();
                println!();
                std::process::exit(2);
            };
            let path = PathBuf::from(&arg);
            if !path.exists() {
                eprintln!("文件不存在: {}", path.display());
                std::process::exit(1);
            }
            if path.is_dir() {
                match compress_zip(&path) {
                    Ok(target) => println!("已压缩到 {}", target.display()),
                    Err(e) => fail(format!("压缩失败: {e}")),
                }
            } else if let Err(e) = extract_one(&path) {
                fail(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_version_threshold_chooses_restore() {
        // git >= 2.23 -> restore; older (incl. vendor suffixes) -> checkout fallback.
        assert!(git_version_at_least("git version 2.55.0.windows.3", 2, 23));
        assert!(git_version_at_least("git version 2.23.0", 2, 23));
        assert!(git_version_at_least("git version 3.0.0", 2, 23));
        assert!(!git_version_at_least("git version 2.22.9", 2, 23));
        assert!(!git_version_at_least("git version 2.20.1.windows.1", 2, 23));
        assert!(!git_version_at_least("git version 1.9.5", 2, 23));
        assert!(!git_version_at_least("git version garbage", 2, 23));
    }

    #[test]
    fn git_only_requires_exactly_dotgit() {
        let dir = std::env::temp_dir().join("peel_test_gitonly");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git").join("HEAD"), b"ref: refs/heads/master").unwrap();
        assert!(is_git_only_archive(&dir));
        // a sibling working-tree file means the archive wasn't .git-only
        std::fs::write(dir.join("readme.txt"), b"x").unwrap();
        assert!(!is_git_only_archive(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn complete_repo_detection() {
        let repo = std::env::temp_dir().join("peel_test_repo");
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        assert!(!is_complete_git_repo(&repo)); // no .git yet
        let git = repo.join(".git");
        std::fs::create_dir_all(git.join("objects")).unwrap();
        std::fs::create_dir_all(git.join("refs")).unwrap();
        std::fs::write(git.join("HEAD"), b"ref: refs/heads/master").unwrap();
        assert!(is_complete_git_repo(&repo));

        // .git as a *file* (submodule pointer) is not a standalone repo
        let sub = std::env::temp_dir().join("peel_test_sub");
        let _ = std::fs::remove_dir_all(&sub);
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), b"gitdir: ../elsewhere/.git").unwrap();
        assert!(!is_complete_git_repo(&sub));

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&sub);
    }

    #[test]
    fn kind_detection_prefers_extension_then_magic() {
        let dir = std::env::temp_dir().join("peel_test_kind");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let rar = dir.join("a.rar");
        std::fs::write(&rar, b"Rar!\x1A\x07\x01\x00rest").unwrap();
        assert_eq!(detect_kind(&rar), Kind::Rar);

        let sevenz = dir.join("b.7z");
        std::fs::write(&sevenz, b"7z\xBC\xAF\x27\x1Crest").unwrap();
        assert_eq!(detect_kind(&sevenz), Kind::SevenZ);

        let zip = dir.join("c.zip");
        std::fs::write(&zip, b"PK\x03\x04rest").unwrap();
        assert_eq!(detect_kind(&zip), Kind::Zip);

        // extensionless file: magic bytes decide
        let mystery = dir.join("mystery");
        std::fs::write(&mystery, b"Rar!\x1A\x07\x00rest").unwrap();
        assert_eq!(detect_kind(&mystery), Kind::Rar);

        // extension wins even when the bytes disagree
        let liar = dir.join("d.rar");
        std::fs::write(&liar, b"PK\x03\x04rest").unwrap();
        assert_eq!(detect_kind(&liar), Kind::Rar);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dict_recent_password_wins_and_dedupes() {
        let dir = std::env::temp_dir().join("peel_test_dict");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("peel").join("passwords.txt");

        assert!(dict::load_from(&path).is_empty()); // missing file -> empty
        assert!(dict::add_to(&path, "alpha").unwrap());
        assert!(dict::add_to(&path, "beta").unwrap());
        assert_eq!(dict::load_from(&path), vec!["beta", "alpha"]);

        // re-adding an existing password is not "new", but it moves to the front
        assert!(!dict::add_to(&path, "alpha").unwrap());
        assert_eq!(dict::load_from(&path), vec!["alpha", "beta"]);

        // promote is a silent no-op for unknown passwords
        dict::promote_in(&path, "gamma").unwrap();
        assert_eq!(dict::load_from(&path), vec!["alpha", "beta"]);
        dict::promote_in(&path, "beta").unwrap();
        assert_eq!(dict::load_from(&path), vec!["beta", "alpha"]);

        assert!(dict::remove_from(&path, "beta").unwrap());
        assert!(!dict::remove_from(&path, "beta").unwrap());
        assert_eq!(dict::load_from(&path), vec!["alpha"]);

        assert!(dict::clear_at(&path).unwrap());
        assert!(!dict::clear_at(&path).unwrap());
        assert!(dict::load_from(&path).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dict_rejects_unstorable_passwords() {
        let dir = std::env::temp_dir().join("peel_test_dict_bad");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("passwords.txt");
        assert!(dict::add_to(&path, "").is_err());
        assert!(dict::add_to(&path, "line\nbreak").is_err());
        assert!(dict::load_from(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
