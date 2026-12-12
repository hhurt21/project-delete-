//! 自分のファイルの見直し（ダウンロードなど）・同じファイル探し・展開済みの圧縮ファイル
//! ここで一覧に出したものだけ、ごみ箱へ送る／消すことができる
#[allow(unused_imports)]
use crate::ssort::SSort;
use crate::fsops::{self, mtime_ms};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Cat {
    Installer,
    Archive,
    DiskImage,
    Video,
    Audio,
    Picture,
    Document,
    Other,
}

pub fn cat_of(name: &str) -> Cat {
    let lower = name.to_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    match ext {
        "exe" | "msi" | "msix" | "msixbundle" | "appx" => Cat::Installer,
        "zip" | "rar" | "7z" | "gz" | "tgz" | "xz" | "bz2" | "tar" | "lzh" | "cab" => Cat::Archive,
        "iso" | "nsp" | "xci" | "nsz" | "mds" | "mdf" | "cue" | "img" | "ccd" | "cdi" | "chd" | "wbfs" | "vhd"
        | "vhdx" => Cat::DiskImage,
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "flv" | "ts" | "m2ts" => Cat::Video,
        "mp3" | "flac" | "wav" | "m4a" | "aac" | "ogg" | "opus" | "wma" => Cat::Audio,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "psd" | "heic" => Cat::Picture,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "epub" => Cat::Document,
        _ => Cat::Other,
    }
}

// ---------- 一覧に出したもの（ここに無いものは消さない） ----------

#[derive(Clone)]
struct Listed {
    /// 同じファイルの組の番号（全部は消させないため）
    group: Option<u64>,
}

static LISTED: Mutex<Option<HashMap<String, Listed>>> = Mutex::new(None);
static GROUPS: Mutex<Option<HashMap<u64, Vec<String>>>> = Mutex::new(None);

fn key(p: &Path) -> String {
    p.display().to_string().to_lowercase()
}

fn listed_insert(p: &Path, group: Option<u64>) {
    LISTED.lock().unwrap().get_or_insert_with(HashMap::new).insert(key(p), Listed { group });
}

// ---------- 見直し（フォルダの直下を種類ごとに） ----------

#[derive(Serialize)]
pub struct ReviewEntry {
    name: String,
    path: String,
    is_dir: bool,
    bytes: u64,
    newest: i64,
    /// フォルダなら中で一番大きい種類
    cat: Cat,
    /// 圧縮ファイルと展開したフォルダの両方があるとき、相手の名前
    pair: Option<String>,
}

#[derive(Serialize)]
pub struct Review {
    dir: String,
    total: u64,
    entries: Vec<ReviewEntry>,
    seconds: f64,
}

/// フォルダの中身の合計・一番新しい時刻・種類ごとの大きさ
fn walk_cats(dir: &Path) -> (u64, i64, HashMap<Cat, u64>) {
    let Ok(rd) = fs::read_dir(dir) else { return (0, 0, HashMap::new()) };
    let entries: Vec<_> = rd.flatten().collect();
    entries
        .par_iter()
        .map(|e| {
            let Ok(ft) = e.file_type() else { return (0, 0, HashMap::new()) };
            if ft.is_symlink() {
                (0, 0, HashMap::new())
            } else if ft.is_dir() {
                walk_cats(&e.path())
            } else {
                let Ok(md) = e.metadata() else { return (0, 0, HashMap::new()) };
                let mut m = HashMap::new();
                m.insert(cat_of(&e.file_name().to_string_lossy()), md.len());
                (md.len(), mtime_ms(&md), m)
            }
        })
        .reduce(
            || (0, 0, HashMap::new()),
            |mut a, b| {
                a.0 += b.0;
                a.1 = a.1.max(b.1);
                for (k, v) in b.2 {
                    *a.2.entry(k).or_insert(0) += v;
                }
                a
            },
        )
}

/// 圧縮ファイルの名前から、展開したときのフォルダ名を推し量る（abc.zip・abc.part1.rar・abc.tar.gz → abc）
fn archive_stem(name: &str) -> Option<String> {
    if cat_of(name) != Cat::Archive {
        return None;
    }
    let lower = name.to_lowercase();
    let mut stem = &lower[..lower.rfind('.')?];
    for suf in [".tar", ".part1", ".part01", ".part001"] {
        if let Some(s) = stem.strip_suffix(suf) {
            stem = s;
        }
    }
    Some(stem.trim().to_string())
}

pub fn review(dir: &Path) -> Result<Review, String> {
    let started = std::time::Instant::now();
    let rd = fs::read_dir(dir).map_err(|e| format!("{} を開けません: {e}", dir.display()))?;
    let raw: Vec<_> = rd.flatten().collect();
    let mut entries: Vec<ReviewEntry> = raw
        .par_iter()
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            if ft.is_symlink() {
                return None;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.eq_ignore_ascii_case("desktop.ini") {
                return None;
            }
            let (bytes, newest, cat) = if ft.is_dir() {
                let (b, n, cats) = walk_cats(&e.path());
                let cat = cats.into_iter().max_by_key(|(_, v)| *v).map(|(k, _)| k).unwrap_or(Cat::Other);
                let n = if n > 0 { n } else { e.metadata().map(|m| mtime_ms(&m)).unwrap_or(0) };
                (b, n, cat)
            } else {
                let md = e.metadata().ok()?;
                (md.len(), mtime_ms(&md), cat_of(&name))
            };
            Some(ReviewEntry { name, path: e.path().display().to_string(), is_dir: ft.is_dir(), bytes, newest, cat, pair: None })
        })
        .collect();
    // 圧縮ファイルと、同じ名前のフォルダ
    let folders: HashMap<String, String> =
        entries.iter().filter(|e| e.is_dir).map(|e| (e.name.to_lowercase().trim().to_string(), e.name.clone())).collect();
    let mut pairs: Vec<(String, String)> = Vec::new();
    for e in entries.iter_mut().filter(|e| !e.is_dir) {
        if let Some(folder) = archive_stem(&e.name).and_then(|s| folders.get(&s)) {
            e.pair = Some(folder.clone());
            pairs.push((folder.to_lowercase(), e.name.clone()));
        }
    }
    for e in entries.iter_mut().filter(|e| e.is_dir) {
        if let Some((_, arc)) = pairs.iter().find(|(f, _)| *f == e.name.to_lowercase()) {
            e.pair = Some(arc.clone());
        }
    }
    entries.ssort_by(|a, b| b.bytes.cmp(&a.bytes));
    for e in &entries {
        listed_insert(Path::new(&e.path), None);
    }
    let total = entries.iter().map(|e| e.bytes).sum();
    Ok(Review { dir: dir.display().to_string(), total, entries, seconds: started.elapsed().as_secs_f64() })
}

// ---------- 同じファイルを探す ----------

/// 同じファイル探しで入らないフォルダ（Windows・アプリ・ゲームの中身・作業フォルダ）
fn skip_dir(name: &str) -> bool {
    let n = name.to_lowercase();
    matches!(
        n.as_str(),
        "windows"
            | "program files"
            | "program files (x86)"
            | "programdata"
            | "appdata"
            | "$recycle.bin"
            | "system volume information"
            | "steamapps"
            | "node_modules"
            | ".git"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".cargo"
            | ".rustup"
    ) || n.starts_with("target")
}

fn collect_files(dir: &Path, min: u64, out: &Mutex<Vec<(u64, PathBuf, i64)>>, seen: &AtomicU64) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let entries: Vec<_> = rd.flatten().collect();
    entries.par_iter().for_each(|e| {
        let Ok(ft) = e.file_type() else { return };
        if ft.is_symlink() {
            return;
        }
        if ft.is_dir() {
            if !skip_dir(&e.file_name().to_string_lossy()) {
                collect_files(&e.path(), min, out, seen);
            }
        } else if let Ok(md) = e.metadata() {
            seen.fetch_add(1, Ordering::Relaxed);
            if md.len() >= min {
                out.lock().unwrap().push((md.len(), e.path(), mtime_ms(&md)));
            }
        }
    });
}

/// 先頭・真ん中・末尾 64KB ずつの指紋（大きさが同じものを手早くふるい分ける）
fn quick_hash(p: &Path, len: u64) -> Option<[u8; 32]> {
    const CHUNK: u64 = 64 * 1024;
    let mut f = fs::File::open(p).ok()?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK as usize];
    for off in [0, len.saturating_sub(CHUNK) / 2, len.saturating_sub(CHUNK)] {
        f.seek(SeekFrom::Start(off)).ok()?;
        let n = f.read(&mut buf).ok()?;
        h.update(&buf[..n]);
    }
    Some(*h.finalize().as_bytes())
}

fn full_hash(p: &Path, done: &AtomicU64) -> Option<[u8; 32]> {
    let mut f = fs::File::open(p).ok()?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        done.fetch_add(n as u64, Ordering::Relaxed);
    }
    Some(*h.finalize().as_bytes())
}

#[derive(Serialize)]
pub struct DupFile {
    path: String,
    newest: i64,
}

#[derive(Serialize)]
pub struct DupGroup {
    id: u64,
    /// 1つの大きさ
    bytes: u64,
    files: Vec<DupFile>,
}

#[derive(Serialize)]
pub struct DupReply {
    groups: Vec<DupGroup>,
    /// 1つずつ残したときに空く量
    wasted: u64,
    files_seen: u64,
    seconds: f64,
}

/// 進み具合（画面に出す）
pub struct DupProgress {
    pub seen: AtomicU64,
    pub hashed: AtomicU64,
    pub to_hash: AtomicU64,
}

pub fn duplicates(roots: &[PathBuf], min: u64, prog: &DupProgress) -> DupReply {
    let started = std::time::Instant::now();
    let files = Mutex::new(Vec::new());
    for r in roots {
        collect_files(r, min, &files, &prog.seen);
    }
    let mut files = files.into_inner().unwrap();
    // 同じ場所が重なって入ったものは1つに
    files.ssort_by(|a, b| key(&a.1).cmp(&key(&b.1)));
    files.dedup_by(|a, b| key(&a.1) == key(&b.1));
    let mut by_size: HashMap<u64, Vec<(PathBuf, i64)>> = HashMap::new();
    for (len, p, t) in files {
        by_size.entry(len).or_default().push((p, t));
    }
    let candidates: Vec<(u64, Vec<(PathBuf, i64)>)> = by_size.into_iter().filter(|(_, v)| v.len() > 1).collect();
    // 手早い指紋でふるい分け
    let narrowed: Vec<(u64, Vec<(PathBuf, i64)>)> = candidates
        .into_par_iter()
        .flat_map_iter(|(len, v)| {
            let mut m: HashMap<[u8; 32], Vec<(PathBuf, i64)>> = HashMap::new();
            for (p, t) in v {
                if let Some(h) = quick_hash(&p, len) {
                    m.entry(h).or_default().push((p, t));
                }
            }
            m.into_values().filter(|g| g.len() > 1).map(move |g| (len, g)).collect::<Vec<_>>()
        })
        .collect();
    prog.to_hash.store(narrowed.iter().map(|(len, g)| len * g.len() as u64).sum(), Ordering::Relaxed);
    // 中身を全部読んで確かめる
    let mut groups: Vec<(u64, Vec<(PathBuf, i64)>)> = narrowed
        .into_par_iter()
        .flat_map_iter(|(len, g)| {
            let mut m: HashMap<[u8; 32], Vec<(PathBuf, i64)>> = HashMap::new();
            for (p, t) in g {
                if let Some(h) = full_hash(&p, &prog.hashed) {
                    m.entry(h).or_default().push((p, t));
                }
            }
            m.into_values().filter(|g| g.len() > 1).map(move |g| (len, g)).collect::<Vec<_>>()
        })
        .collect();
    groups.ssort_by(|a, b| (b.0 * (b.1.len() as u64 - 1)).cmp(&(a.0 * (a.1.len() as u64 - 1))));
    let mut gmap = HashMap::new();
    let mut out = Vec::new();
    for (i, (len, mut g)) in groups.into_iter().enumerate() {
        let id = i as u64 + 1;
        g.ssort_by(|a, b| a.0.cmp(&b.0));
        for (p, _) in &g {
            listed_insert(p, Some(id));
        }
        gmap.insert(id, g.iter().map(|(p, _)| key(p)).collect());
        out.push(DupGroup {
            id,
            bytes: len,
            files: g.into_iter().map(|(p, t)| DupFile { path: p.display().to_string(), newest: t }).collect(),
        });
    }
    *GROUPS.lock().unwrap() = Some(gmap);
    let wasted = out.iter().map(|g| g.bytes * (g.files.len() as u64 - 1)).sum();
    DupReply { groups: out, wasted, files_seen: prog.seen.load(Ordering::Relaxed), seconds: started.elapsed().as_secs_f64() }
}

// ---------- ごみ箱へ送る・消す ----------

#[derive(Serialize)]
pub struct TrashReply {
    /// 送った（消した）ものの大きさの合計
    pub bytes: u64,
    pub count: usize,
    /// 消さなかったものと理由
    pub skipped: Vec<String>,
    /// すぐ消したとき、ドライブの空きが増えた量
    pub disk_freed: Option<i64>,
}

fn size_of(p: &Path) -> u64 {
    if p.is_dir() {
        fsops::measure(p).bytes
    } else {
        fs::metadata(p).map(|m| m.len()).unwrap_or(0)
    }
}

/// 一覧に出したものかどうか・同じファイルを全部消そうとしていないかを確かめて、消してよいものだけ返す
fn checked(paths: &[String], skipped: &mut Vec<String>) -> Vec<PathBuf> {
    let listed = LISTED.lock().unwrap().clone().unwrap_or_default();
    let groups = GROUPS.lock().unwrap().clone().unwrap_or_default();
    let want: Vec<String> = paths.iter().map(|p| key(Path::new(p))).collect();
    let mut ok = Vec::new();
    for p in paths {
        let path = PathBuf::from(p);
        let Some(l) = listed.get(&key(&path)) else {
            skipped.push(format!("{p}：一覧に出したものではないので消しません"));
            continue;
        };
        if !path.exists() {
            continue;
        }
        if let Some(g) = l.group.and_then(|id| groups.get(&id)) {
            // 組の中で、消さずに残るものが1つは要る
            let remains = g.iter().any(|m| !want.contains(m) && Path::new(m).exists());
            if !remains {
                skipped.push(format!("{p}：同じファイルが1つも残らなくなるので消しません"));
                continue;
            }
        }
        if path.is_dir() && crate::is_running_under(&path) {
            skipped.push(format!("{p}：この中のプログラムが動いているので消しません"));
            continue;
        }
        ok.push(path);
    }
    ok
}

pub fn trash(paths: &[String], permanent: bool) -> TrashReply {
    let mut skipped = Vec::new();
    let ok = checked(paths, &mut skipped);
    let bytes: u64 = ok.par_iter().map(|p| size_of(p)).sum();
    let drives: Vec<String> = crate::fixed_drives();
    let free = || drives.iter().filter_map(|d| fsops::free_space(Path::new(d))).sum::<u64>();
    let before = free();
    let mut count = 0;
    if permanent {
        let prog = fsops::Progress::default();
        for p in &ok {
            if p.is_dir() {
                fsops::remove_tree(p, &prog);
            } else {
                fsops::remove_file_counted(p, &prog);
            }
            count += 1;
        }
        let first = prog.first_error.lock().unwrap().clone();
        if let Some(e) = first {
            skipped.push(format!("消せなかったファイルが {} 個あります（例：{e}）", prog.failed.load(Ordering::Relaxed)));
        }
    } else {
        for p in &ok {
            match send_to_recycle_bin(p) {
                Ok(()) => count += 1,
                Err(e) => skipped.push(format!("{}：{e}", p.display())),
            }
        }
    }
    for p in &ok {
        if !p.exists() {
            LISTED.lock().unwrap().get_or_insert_with(HashMap::new).remove(&key(p));
        }
    }
    let disk_freed = permanent.then(|| free() as i64 - before as i64);
    TrashReply { bytes, count, skipped, disk_freed }
}

/// ごみ箱へ送る。ごみ箱に入りきらないときは、Windows が「完全に消します」と確かめる
#[cfg(windows)]
fn send_to_recycle_bin(p: &Path) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHFileOperationW, SHFILEOPSTRUCTW};
    // 終わりに NUL が2つ要る
    let w: Vec<u16> = p.as_os_str().to_string_lossy().encode_utf16().chain([0, 0]).collect();
    const FO_DELETE: u32 = 3;
    // FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING
    let flags: u16 = 0x0040 | 0x0010 | 0x0004 | 0x0400 | 0x4000;
    let mut op = SHFILEOPSTRUCTW { wFunc: FO_DELETE, pFrom: PCWSTR(w.as_ptr()), fFlags: flags, ..Default::default() };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 {
        return Err(format!("ごみ箱へ送れませんでした（コード {r}）"));
    }
    if op.fAnyOperationsAborted.as_bool() || p.exists() {
        return Err("ごみ箱へ送るのをやめました".into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn send_to_recycle_bin(_p: &Path) -> Result<(), String> {
    Err("Windows だけです".into())
}
