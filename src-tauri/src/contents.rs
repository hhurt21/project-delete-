//! Rust の作業フォルダの中身を、プロジェクト別・1件ずつに分ける
//!
//! ひとまとめにした置き場（_cargo-target など）では、フォルダの名前だけでは
//! どのプロジェクトのものか分からない。cargo が部品ごとに残す記録（fingerprint）に
//! 「この部品は、どの部品を使って作ったか」があるので、プロジェクト自身の部品から
//! たどって「どのプロジェクトが使った部品か」を出す。
#[allow(unused_imports)]
use crate::ssort::SSort;
use crate::fsops::{measure, mtime_ms};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum What {
    /// 途中の記録（incremental）
    Incremental,
    /// プロジェクト自身のコードから作った部品
    Own,
    /// ダウンロードした部品
    Dep,
    /// できあがった exe・dll
    Exe,
    /// できあがったものに付くファイル（pdb・d・rlib など）
    Support,
    /// 動かしたときの設定・記録など（消さない）
    Keep,
}

#[derive(Serialize, Clone)]
pub struct Row {
    /// 並びの中の番号（消すときに使う）
    pub id: usize,
    pub what: What,
    /// debug・release など
    pub profile: String,
    pub title: String,
    pub note: String,
    /// この中身の持ち主（プロジェクトの名前）
    pub owner: Option<String>,
    /// 使ったプロジェクト（ダウンロードした部品のとき）
    pub users: Vec<String>,
    pub bytes: u64,
    pub newest: i64,
    /// まとめた数
    pub count: usize,
    /// 中間ファイルと同じ実体（片方だけ消しても空きは増えない）
    pub linked: bool,
    pub deletable: bool,
    /// 画面に出す場所（1つ目だけ）
    pub path: String,
    #[serde(skip)]
    pub paths: Vec<PathBuf>,
}

#[derive(Serialize, Clone)]
pub struct ProjectRef {
    pub name: String,
    pub path: String,
}

#[derive(Serialize)]
pub struct Contents {
    pub path: String,
    /// 測った回の番号（画面が古いまま消すのを防ぐ）
    pub gen: u64,
    /// 同じ実体を二重に数えない合計
    pub bytes: u64,
    pub seconds: f64,
    pub projects: Vec<ProjectRef>,
    pub rows: Vec<Row>,
}

// ---------- 置き場にあるプロジェクトの名前 ----------

#[derive(Default)]
struct Names {
    /// Cargo.toml の [package] の名前 → プロジェクト
    packages: HashMap<String, BTreeSet<String>>,
    /// 作るもの（lib・bin・example など）の名前（- は _ にそろえる）→ プロジェクト
    crates: HashMap<String, BTreeSet<String>>,
    projects: BTreeMap<String, String>,
}

fn crate_name(s: &str) -> String {
    s.replace('-', "_")
}

fn joined(set: &BTreeSet<String>) -> String {
    set.iter().cloned().collect::<Vec<_>>().join(" か ")
}

/// Cargo.toml から (パッケージ名, 作るものの名前)
fn read_manifest(txt: &str) -> (Option<String>, Vec<String>) {
    let (mut pkg, mut targets, mut section) = (None, Vec::new(), String::new());
    for line in txt.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            section = l.split('#').next().unwrap_or("").trim().trim_matches(['[', ']']).trim().to_string();
            continue;
        }
        let Some(v) = l.strip_prefix("name").and_then(|r| r.trim_start().strip_prefix('=')) else { continue };
        let Some(name) = v.trim().trim_start_matches(['"', '\'']).split(['"', '\'']).next().filter(|s| !s.is_empty()) else {
            continue;
        };
        match section.as_str() {
            "package" => pkg = Some(name.to_string()),
            "lib" | "bin" | "example" | "test" | "bench" => targets.push(name.to_string()),
            _ => {}
        }
    }
    (pkg, targets)
}

impl Names {
    fn add_manifest(&mut self, dir: &Path, project: &str) {
        let Ok(txt) = fs::read_to_string(dir.join("Cargo.toml")) else { return };
        let (pkg, mut targets) = read_manifest(&txt);
        let Some(pkg) = pkg else { return };
        // 名前を書かなくても cargo が見つけるもの
        for sub in ["src\\bin", "examples", "tests", "benches"] {
            for e in fs::read_dir(dir.join(sub)).into_iter().flatten().flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "rs") || p.join("main.rs").is_file() {
                    targets.extend(p.file_stem().map(|s| s.to_string_lossy().into_owned()));
                }
            }
        }
        targets.push(pkg.clone());
        for t in targets {
            self.crates.entry(crate_name(&t)).or_default().insert(project.to_string());
        }
        self.packages.entry(pkg).or_default().insert(project.to_string());
    }

    fn walk(&mut self, dir: &Path, project: &str, depth: usize) {
        self.add_manifest(dir, project);
        if depth == 0 {
            return;
        }
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_lowercase();
            let skip = n.starts_with('.') || n.starts_with("target") || matches!(n.as_str(), "node_modules" | "venv" | "src");
            if e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) && !skip && !crate::scan::is_cargo_target(&e.path()) {
                self.walk(&e.path(), project, depth - 1);
            }
        }
    }

    fn collect(base: &Path, target: &Path) -> Names {
        let mut n = Names::default();
        for e in fs::read_dir(base).into_iter().flatten().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if !e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) || name.starts_with('.') || crate::scan::is_cargo_target(&p) {
                continue;
            }
            n.walk(&p, &name, 5);
            n.projects.insert(name, p.display().to_string());
        }
        // 置き場の外にある、ふつうの target（プロジェクトの中にあるもの）
        if let Some(parent) = target.parent().filter(|p| !p.starts_with(base)) {
            let name = parent.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
            n.walk(parent, &name, 3);
            n.projects.insert(name, parent.display().to_string());
        }
        n
    }

    fn of_crate(&self, name: &str) -> Option<String> {
        self.crates.get(&crate_name(name)).map(joined)
    }
}

// ---------- 部品 ----------

struct Unit {
    path: PathBuf,
    pkg: String,
    /// 「bin-アプリ名」「lib-名前」など
    labels: Vec<String>,
    version: String,
    /// 置き場の中のコードか（分からなければ None）
    local: Option<bool>,
    hashes: Vec<u64>,
    deps: Vec<u64>,
    bytes: u64,
    newest: i64,
}

fn is_hash(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 「名前-16桁」を分ける
fn split_hash(s: &str) -> Option<(&str, &str)> {
    s.rsplit_once('-').filter(|(n, h)| !n.is_empty() && is_hash(h))
}

/// fingerprint の中の記録を読む
fn read_fingerprint(dir: &Path, u: &mut Unit) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(label) = name.strip_suffix(".json") else { continue };
        u.labels.push(label.to_string());
        if let Ok(hex) = fs::read_to_string(dir.join(label)) {
            // 記録は小さい桁から並んだ16進
            if let Ok(v) = u64::from_str_radix(hex.trim(), 16) {
                u.hashes.push(v.swap_bytes());
            }
        }
        let Some(j) = fs::read(e.path()).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else {
            continue;
        };
        for d in j["deps"].as_array().into_iter().flatten() {
            u.deps.extend(d.get(3).and_then(|x| x.as_u64()));
        }
    }
}

/// .d（元のファイルの一覧）の頭だけ読み、ダウンロードした部品か、自分のコードかを見る
fn read_source(out: &Path, u: &mut Unit) {
    for e in fs::read_dir(out).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "d") {
            continue;
        }
        let mut buf = Vec::new();
        if fs::File::open(&p).and_then(|f| f.take(8192).read_to_end(&mut buf)).is_err() {
            continue;
        }
        let txt = String::from_utf8_lossy(&buf).replace('/', "\\");
        let remote = ["\\registry\\src\\", "\\git\\checkouts\\", "\\rustlib\\src\\"].iter().find_map(|m| txt.split_once(m));
        u.local = Some(remote.is_none());
        if let Some((_, rest)) = remote {
            // index.crates.io-xxxx\serde-1.0.229\src\lib.rs
            let folder = rest.split('\\').nth(1).unwrap_or("");
            if let Some(v) = folder.strip_prefix(&format!("{}-", u.pkg)) {
                u.version = v.to_string();
            }
        }
        return;
    }
}

fn unit(path: PathBuf, pkg: &str, fingerprint: &Path, out: &Path) -> Unit {
    let m = measure(&path);
    let mut u = Unit {
        path,
        pkg: pkg.to_string(),
        labels: Vec::new(),
        version: String::new(),
        local: None,
        hashes: Vec::new(),
        deps: Vec::new(),
        bytes: m.bytes,
        newest: m.newest,
    };
    read_fingerprint(fingerprint, &mut u);
    read_source(out, &mut u);
    u
}

fn label_ja(label: &str) -> String {
    // 長い方から比べる
    const T: &[(&str, &str)] = &[
        ("run-build-script-", "ビルド用の小道具の結果"),
        ("build-script-", "ビルド用の小道具"),
        ("test-integration-test-", "テスト"),
        ("test-example-", "テスト"),
        ("test-lib-", "テスト"),
        ("test-bin-", "テスト"),
        ("example-", "試し用のプログラム"),
        ("bench-", "速さを測るプログラム"),
        ("doc-", "説明書"),
        ("bin-", "アプリ本体"),
        ("lib-", "ライブラリ"),
    ];
    for (p, ja) in T {
        if let Some(rest) = label.strip_prefix(p) {
            return if p.contains("build-script") { ja.to_string() } else { format!("{ja} {rest}") };
        }
    }
    "中間ファイル".into()
}

/// 部品ごとに、使ったプロジェクトを出す
fn users_of(units: &[Unit], owners: &[Option<String>]) -> Vec<BTreeSet<String>> {
    let mut by_hash: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, u) in units.iter().enumerate() {
        for h in &u.hashes {
            by_hash.entry(*h).or_default().push(i);
        }
    }
    let mut starts: BTreeMap<&String, Vec<usize>> = BTreeMap::new();
    for (i, o) in owners.iter().enumerate() {
        if let Some(o) = o {
            starts.entry(o).or_default().push(i);
        }
    }
    let mut out = vec![BTreeSet::new(); units.len()];
    for (project, start) in starts {
        let mut seen: HashSet<usize> = start.iter().copied().collect();
        let mut stack = start;
        while let Some(i) = stack.pop() {
            out[i].insert(project.clone());
            for d in units[i].deps.iter().filter_map(|h| by_hash.get(h)).flatten() {
                if seen.insert(*d) {
                    stack.push(*d);
                }
            }
        }
    }
    out
}

fn subdirs(dir: &Path) -> Vec<(String, PathBuf)> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect()
}

/// 1つの構成（debug など）の部品を集める。
/// 今の cargo は build\名前\16桁\、前の cargo は .fingerprint\名前-16桁・build\名前-16桁・deps
fn collect_units(base: &Path) -> Vec<Unit> {
    let mut jobs: Vec<(String, PathBuf, PathBuf, PathBuf)> = Vec::new();
    for (name, p) in subdirs(&base.join("build")) {
        if let Some((pkg, _)) = split_hash(&name) {
            jobs.push((pkg.to_string(), p.clone(), p.join("-"), p));
            continue;
        }
        for (h, q) in subdirs(&p) {
            if is_hash(&h) {
                jobs.push((name.clone(), q.clone(), q.join("fingerprint"), q.join("out")));
            }
        }
    }
    for (name, p) in subdirs(&base.join(".fingerprint")) {
        if let Some((pkg, _)) = split_hash(&name) {
            jobs.push((pkg.to_string(), p.clone(), p.clone(), p.join("-")));
        }
    }
    jobs.into_par_iter().map(|(pkg, p, fp, out)| unit(p, &pkg, &fp, &out)).collect()
}

#[cfg(windows)]
fn has_other_links(p: &Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let Ok(f) = fs::File::open(p) else { return false };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.is_ok() && info.nNumberOfLinks > 1
}

#[cfg(not(windows))]
fn has_other_links(_p: &Path) -> bool {
    false
}

/// できあがったファイルの持ち主。.d に書かれた元のファイルの場所を先に見る
fn owner_of_output(file: &Path, names: &Names) -> Option<String> {
    let full = file.file_name()?.to_string_lossy().into_owned();
    let stem = full.split('.').next().unwrap_or(&full).to_string();
    let dir = file.parent()?;
    let lib = stem.strip_prefix("lib").unwrap_or(&stem).to_string();
    for s in [stem.clone(), stem.replace('_', "-")] {
        let Ok(txt) = fs::read_to_string(dir.join(format!("{s}.d"))) else { continue };
        let txt = txt.replace('/', "\\").to_lowercase();
        let best = names
            .projects
            .iter()
            .map(|(n, p)| (txt.matches(&format!("{}\\", p.to_lowercase().replace(' ', "\\ "))).count(), n))
            .max_by_key(|x| x.0);
        if let Some((c, n)) = best {
            if c > 0 {
                return Some(n.clone());
            }
        }
    }
    names.of_crate(&stem).or_else(|| names.of_crate(&lib))
}

/// 1つの構成の中身
fn profile_rows(base: &Path, profile: &str, names: &Names, rows: &mut Vec<Row>) {
    let units = collect_units(base);
    let mut names_here: HashMap<String, BTreeSet<String>> = HashMap::new();
    let known: HashMap<&str, bool> = units.iter().filter_map(|u| u.local.map(|l| (u.pkg.as_str(), l))).fold(HashMap::new(), |mut m, (k, l)| {
        // 同じ名前でダウンロードした方もあるときは、自分のコードと決めつけない
        m.entry(k).and_modify(|x| *x &= l).or_insert(l);
        m
    });
    let owners: Vec<Option<String>> = units
        .iter()
        .map(|u| {
            let local = u.local.or(known.get(u.pkg.as_str()).copied()).unwrap_or(names.packages.contains_key(&u.pkg));
            local.then(|| match names.packages.get(&u.pkg) {
                Some(s) => joined(s),
                None => format!("{}（置き場に見つからないプロジェクト）", u.pkg),
            })
        })
        .collect();
    for (u, o) in units.iter().zip(&owners) {
        let Some(o) = o else { continue };
        for l in &u.labels {
            if let Some(n) = ["bin-", "lib-", "example-", "integration-test-", "bench-"].iter().find_map(|p| l.rsplit_once(p).map(|x| x.1)) {
                names_here.entry(crate_name(n)).or_default().insert(o.clone());
            }
        }
    }
    let users = users_of(&units, &owners);

    // 自分のコード：同じ物のうち一番新しいものと、それより前のものに分ける
    let mut own: BTreeMap<(String, String, String), Vec<usize>> = BTreeMap::new();
    let mut dep: BTreeMap<(String, String, Vec<String>), Vec<usize>> = BTreeMap::new();
    for (i, u) in units.iter().enumerate() {
        match &owners[i] {
            Some(o) => {
                let l = u.labels.first().map(|l| label_ja(l)).unwrap_or_else(|| "中間ファイル".into());
                own.entry((o.clone(), u.pkg.clone(), l)).or_default().push(i);
            }
            None => dep.entry((u.pkg.clone(), u.version.clone(), users[i].iter().cloned().collect())).or_default().push(i),
        }
    }
    let mut push = |what, title: String, note: String, owner: Option<String>, users: Vec<String>, ids: &[usize]| {
        let paths: Vec<PathBuf> = ids.iter().map(|&i| units[i].path.clone()).collect();
        rows.push(Row {
            id: 0,
            what,
            profile: profile.to_string(),
            title,
            note,
            owner,
            users,
            bytes: ids.iter().map(|&i| units[i].bytes).sum(),
            newest: ids.iter().map(|&i| units[i].newest).max().unwrap_or(0),
            count: ids.len(),
            linked: false,
            deletable: true,
            path: paths.first().map(|p| p.display().to_string()).unwrap_or_default(),
            paths,
        });
    };
    for ((owner, pkg, label), mut ids) in own {
        ids.ssort_by(|a, b| units[*b].newest.cmp(&units[*a].newest));
        let (last, before) = ids.split_at(1);
        push(What::Own, format!("{pkg}：{label}"), "いちばん新しいもの".into(), Some(owner.clone()), vec![], last);
        if !before.is_empty() {
            push(What::Own, format!("{pkg}：{label}"), "それより前に作ったもの".into(), Some(owner), vec![], before);
        }
    }
    for ((pkg, version, users), ids) in dep {
        push(What::Dep, format!("{pkg} {version}").trim().to_string(), String::new(), None, users, &ids);
    }

    // 途中の記録（crate名-記号）
    let mut inc: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for (n, p) in subdirs(&base.join("incremental")) {
        let c = n.rsplit_once('-').map(|x| x.0).unwrap_or(&n).to_string();
        inc.entry(c).or_default().push(p);
    }
    for (c, paths) in inc {
        let ms: Vec<_> = paths.par_iter().map(|p| measure(p)).collect();
        let owner = names.of_crate(&c).or_else(|| names_here.get(&c).map(joined));
        rows.push(Row {
            id: 0,
            what: What::Incremental,
            profile: profile.to_string(),
            title: if c == "build_script_build" { "ビルド用の小道具の途中の記録".into() } else { format!("{c} の途中の記録") },
            note: String::new(),
            owner,
            users: vec![],
            bytes: ms.iter().map(|m| m.bytes).sum(),
            newest: ms.iter().map(|m| m.newest).max().unwrap_or(0),
            count: paths.len(),
            linked: false,
            deletable: true,
            path: paths[0].display().to_string(),
            paths,
        });
    }

    // 前の cargo の deps（名前-16桁.拡張子）
    let mut legacy: BTreeMap<String, (Vec<PathBuf>, u64, i64)> = BTreeMap::new();
    for e in fs::read_dir(base.join("deps")).into_iter().flatten().flatten() {
        let Ok(md) = e.metadata() else { continue };
        if !md.is_file() {
            continue;
        }
        let n = e.file_name().to_string_lossy().into_owned();
        let stem = n.split('.').next().unwrap_or("");
        let c = split_hash(stem).map(|x| x.0).unwrap_or(stem);
        let g = legacy.entry(c.strip_prefix("lib").unwrap_or(c).to_string()).or_default();
        g.0.push(e.path());
        g.1 += md.len();
        g.2 = g.2.max(mtime_ms(&md));
    }
    for (c, (paths, bytes, newest)) in legacy {
        let owner = names.of_crate(&c).or_else(|| names_here.get(&c).map(joined));
        rows.push(Row {
            id: 0,
            what: if owner.is_some() { What::Own } else { What::Dep },
            profile: profile.to_string(),
            title: c,
            note: "deps フォルダの部品".into(),
            owner,
            users: vec![],
            bytes,
            newest,
            count: paths.len(),
            linked: false,
            deletable: true,
            path: paths[0].display().to_string(),
            paths,
        });
    }

    // できあがったもの（構成の直下と examples）
    for dir in [base.to_path_buf(), base.join("examples")] {
        let in_examples = dir != base;
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            let p = e.path();
            if ft.is_symlink() || (!ft.is_dir() && name.starts_with('.')) {
                continue;
            }
            if ft.is_dir() {
                if matches!(name.as_str(), "build" | "deps" | "incremental" | ".fingerprint" | "examples") {
                    continue;
                }
                let m = measure(&p);
                let owner = owner_of_output(&p, names);
                rows.push(Row {
                    id: 0,
                    what: What::Keep,
                    profile: profile.to_string(),
                    title: name,
                    note: "動かしたときの設定や記録が入っていることがあるので、ここからは消しません".into(),
                    owner,
                    users: vec![],
                    bytes: m.bytes,
                    newest: m.newest,
                    count: 1,
                    linked: false,
                    deletable: false,
                    path: p.display().to_string(),
                    paths: vec![],
                });
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            let (what, note) = match ext.as_str() {
                "exe" => (What::Exe, if in_examples { "できあがった試し用のプログラム" } else { "できあがったアプリ" }),
                "dll" => (What::Exe, "できあがった部品（アプリを動かすのに要ることがあります）"),
                "pdb" => (What::Support, "不具合を調べるための情報。アプリを動かすのには要りません"),
                "d" => (What::Support, "元のファイルの一覧"),
                "rlib" | "rmeta" | "lib" | "a" | "exp" => (What::Support, "ライブラリのできあがり"),
                // 見覚えのないもの（配るための控えなど）は消さない
                _ => (What::Keep, "cargo が作ったものか分からないので、ここからは消しません"),
            };
            rows.push(Row {
                id: 0,
                what,
                profile: profile.to_string(),
                title: if in_examples { format!("examples\\{name}") } else { name },
                note: note.into(),
                owner: owner_of_output(&p, names),
                users: vec![],
                bytes: md.len(),
                newest: mtime_ms(&md),
                count: 1,
                linked: has_other_links(&p),
                deletable: what != What::Keep,
                path: p.display().to_string(),
                paths: if what == What::Keep { vec![] } else { vec![p] },
            });
        }
    }
}

fn is_profile(dir: &Path) -> bool {
    [".fingerprint", "incremental", "deps", "build", ".cargo-lock", ".cargo-build-lock"].iter().any(|n| dir.join(n).exists())
}

pub fn list(target: &Path, base: &Path, gen: u64) -> Contents {
    let started = std::time::Instant::now();
    let names = Names::collect(base, target);
    let mut rows = Vec::new();
    for (name, p) in subdirs(target) {
        if is_profile(&p) {
            profile_rows(&p, &name, &names, &mut rows);
            continue;
        }
        let inner: Vec<_> = subdirs(&p).into_iter().filter(|(_, q)| is_profile(q)).collect();
        for (n, q) in inner {
            profile_rows(&q, &format!("{name}\\{n}"), &names, &mut rows);
        }
    }
    rows.retain(|r| r.bytes > 0);
    rows.ssort_by(|a, b| b.bytes.cmp(&a.bytes));
    for (i, r) in rows.iter_mut().enumerate() {
        r.id = i;
    }
    let projects = names.projects.into_iter().map(|(name, path)| ProjectRef { name, path }).collect();
    Contents {
        path: target.display().to_string(),
        gen,
        bytes: rows.iter().filter(|r| !r.linked).map(|r| r.bytes).sum(),
        seconds: started.elapsed().as_secs_f64(),
        projects,
        rows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_names() {
        let (p, t) = read_manifest("[package]\nname = \"a-b\" # x\n[[bin]]\nname='c'\n[dependencies]\nname = \"no\"\n[lib]\nname = \"d\"");
        assert_eq!(p.as_deref(), Some("a-b"));
        assert_eq!(t, ["c", "d"]);
    }

    #[test]
    fn hashes() {
        assert_eq!(split_hash("windows-sys-0123456789abcdef"), Some(("windows-sys", "0123456789abcdef")));
        assert_eq!(split_hash("windows-sys"), None);
        assert_eq!(label_ja("test-lib-foo"), "テスト foo");
        assert_eq!(label_ja("run-build-script-build-script-build"), "ビルド用の小道具の結果");
    }

    fn u(hash: u64, deps: &[u64]) -> Unit {
        Unit { path: PathBuf::new(), pkg: String::new(), labels: vec![], version: String::new(), local: None, hashes: vec![hash], deps: deps.to_vec(), bytes: 0, newest: 0 }
    }

    #[test]
    fn shared_and_single_users() {
        // A → 3 → 4、B → 4、5 はどこからも使われない
        let units = [u(1, &[3]), u(2, &[4]), u(3, &[4]), u(4, &[]), u(5, &[])];
        let owners = [Some("A".to_string()), Some("B".to_string()), None, None, None];
        let r: Vec<String> = users_of(&units, &owners).iter().map(|s| s.iter().cloned().collect()).collect();
        assert_eq!(r, ["A", "B", "A", "AB", ""]);
    }
}
