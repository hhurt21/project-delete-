//! プロジェクトの置き場（例: D:\claude）の中を、フォルダごとに測る
#[allow(unused_imports)]
use crate::ssort::SSort;
use crate::fsops::measure;
use crate::kinds::{self, Kind, Level};
use crate::scan::{incremental_dirs, inspect};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// 「見るだけ」のフォルダは、これより小さければ出さない
const VIEW_MIN: u64 = 10 * 1024 * 1024;

struct Hit {
    kind: Kind,
    path: PathBuf,
    bytes: u64,
    /// 中で一番新しいファイルの時刻（ミリ秒・分からなければ 0）
    newest: i64,
}

#[derive(Default)]
struct Tally {
    rust_target: u64,
    node_modules: u64,
    git: u64,
    other: u64,
    /// どの種類にも入らなかったファイルの合計（「見るだけ」の大きさに使う）
    plain: u64,
    newest: i64,
    langs: BTreeSet<&'static str>,
    hits: Vec<Hit>,
}

impl Tally {
    fn join(mut self, o: Tally) -> Tally {
        self.rust_target += o.rust_target;
        self.node_modules += o.node_modules;
        self.git += o.git;
        self.other += o.other;
        self.plain += o.plain;
        self.newest = self.newest.max(o.newest);
        self.langs.extend(o.langs);
        self.hits.extend(o.hits);
        self
    }
}

use crate::fsops::mtime_ms;

/// 種類の分かったフォルダを数える（中には入らない）
fn tally_kind(p: &Path, kind: Kind) -> Tally {
    let mut t = Tally::default();
    let lang = kinds::info(kind).lang;
    if !lang.is_empty() {
        t.langs.insert(lang);
    }
    match kind {
        Kind::RustTarget => {
            let info = inspect(p);
            t.rust_target = info.bytes;
            t.newest = info.newest;
            for inc in incremental_dirs(p) {
                let bytes = measure(&inc).bytes;
                if bytes > 0 {
                    t.hits.push(Hit { kind: Kind::RustIncremental, path: inc, bytes, newest: 0 });
                }
            }
            t.hits.push(Hit { kind, path: p.to_path_buf(), bytes: info.bytes, newest: info.newest });
        }
        _ => {
            let m = measure(p);
            if kind == Kind::NodeModules {
                t.node_modules = m.bytes;
            } else {
                t.other = m.bytes;
            }
            t.newest = m.newest;
            t.hits.push(Hit { kind, path: p.to_path_buf(), bytes: m.bytes, newest: m.newest });
        }
    }
    t
}

/// フォルダ1つ。in_view は「見るだけ」のフォルダの中（入れ子の「見るだけ」は出さない）
fn tally_dir(p: &Path, name: &str, in_view: bool) -> Tally {
    if name.eq_ignore_ascii_case(".git") {
        return Tally { git: measure(p).bytes, ..Default::default() };
    }
    if let Some(kind) = kinds::classify(p) {
        return tally_kind(p, kind);
    }
    let view_here = !in_view && kinds::is_view_name(name);
    let mut t = tally(p, in_view || view_here);
    if view_here && t.plain >= VIEW_MIN {
        t.hits.push(Hit { kind: Kind::View, path: p.to_path_buf(), bytes: t.plain, newest: t.newest });
    }
    t
}

fn tally(dir: &Path, in_view: bool) -> Tally {
    let Ok(rd) = fs::read_dir(dir) else { return Tally::default() };
    let entries: Vec<_> = rd.flatten().collect();
    entries
        .par_iter()
        .map(|e| {
            let Ok(ft) = e.file_type() else { return Tally::default() };
            if ft.is_symlink() {
                return Tally::default();
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if ft.is_dir() {
                return tally_dir(&e.path(), &name, in_view);
            }
            let Ok(md) = e.metadata() else { return Tally::default() };
            let mut t = Tally { other: md.len(), plain: md.len(), newest: mtime_ms(&md), ..Default::default() };
            if let Some(lang) = kinds::lang_of_file(&name) {
                t.langs.insert(lang);
            }
            t
        })
        .reduce(Tally::default, Tally::join)
}

/// 片づけ候補（同じ種類はまとめる）
#[derive(Serialize)]
pub struct Item {
    pub kind: Kind,
    pub level: Level,
    pub lang: &'static str,
    pub title: &'static str,
    pub note: &'static str,
    /// 消した後に戻すコマンド
    pub restore: Option<String>,
    pub paths: Vec<String>,
    pub bytes: u64,
    /// 中で一番新しいファイルの時刻（Rust の作業フォルダなら最後のビルド）。0 は不明
    pub newest: i64,
    /// false のときはボタンを出さない（見るだけ・戻し方が見つからない）
    pub deletable: bool,
    /// target 以外の作業フォルダの名前が出てくるスクリプト・設定（プロジェクトからの場所）
    pub used_by: Vec<String>,
    /// 全プロジェクトの作業フォルダをひとまとめにした置き場（.cargo\config.toml の target-dir）
    pub shared: bool,
}

/// name がそのままの名前で出てくるか（_cargo-target を探すときに _cargo-target-slim を数えない）
fn mentions(txt: &str, name: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    txt.match_indices(name).any(|(i, _)| !txt[..i].ends_with(part) && !txt[i + name.len()..].starts_with(part))
}

/// 置き場の .cargo\config.toml で決めた、ひとまとめの作業フォルダ
fn shared_target(dir: &Path) -> Option<String> {
    let txt = fs::read_to_string(dir.join(".cargo").join("config.toml")).ok()?;
    let v = txt.lines().find_map(|l| l.trim().strip_prefix("target-dir")?.trim_start().strip_prefix('='))?;
    let v = v.trim().trim_start_matches(['"', '\'']).split(['"', '\'']).next()?;
    Some(dir.join(v.replace('/', "\\")).display().to_string().to_lowercase())
}

/// プロジェクトの中のスクリプト・設定から、name が書かれているファイルを探す（3段まで・最大3件）
fn used_by(project: &Path, name: &str) -> Vec<String> {
    const EXTS: &[&str] = &["ps1", "bat", "cmd", "sh", "toml", "json", "md", "yml", "yaml", "py", "rs"];
    let mut out = Vec::new();
    let mut stack = vec![(project.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let fname = e.file_name().to_string_lossy().to_lowercase();
            if ft.is_dir() {
                let skip = fname.starts_with("target") || fname.starts_with("_cargo") || matches!(fname.as_str(), "node_modules" | ".git" | ".venv" | "venv");
                if !skip && depth < 3 && !ft.is_symlink() {
                    stack.push((e.path(), depth + 1));
                }
                continue;
            }
            let ext = fname.rsplit('.').next().unwrap_or("");
            if !EXTS.contains(&ext) || fname == ".gitignore" || e.metadata().map(|m| m.len() > 1_000_000).unwrap_or(true) {
                continue;
            }
            if fs::read_to_string(e.path()).is_ok_and(|txt| mentions(&txt, name)) {
                let rel = e.path().strip_prefix(project).map(|r| r.display().to_string()).unwrap_or_default();
                out.push(rel);
                if out.len() >= 3 {
                    return out;
                }
            }
        }
    }
    out.ssort();
    out
}

fn items_of(hits: Vec<Hit>) -> Vec<Item> {
    // (種類, 消せるか, 戻し方) ごとにまとめる。「見るだけ」と Rust の作業フォルダは1つずつ
    // （target・target-slim など用途が違うので、別々に選んで消せるようにする）
    type GroupKey = (Kind, bool, Option<String>, String);
    type GroupVal = (Vec<String>, u64, i64);
    let mut groups: BTreeMap<GroupKey, GroupVal> = BTreeMap::new();
    for h in hits {
        let restore = kinds::restore(h.kind, &h.path);
        let deletable = kinds::deletable(h.kind, &h.path);
        let solo = if matches!(h.kind, Kind::View | Kind::RustTarget) {
            h.path.display().to_string()
        } else {
            String::new()
        };
        let g = groups.entry((h.kind, deletable, restore, solo)).or_default();
        g.0.push(h.path.display().to_string());
        g.1 += h.bytes;
        g.2 = g.2.max(h.newest);
    }
    let mut items: Vec<Item> = groups
        .into_iter()
        .map(|((kind, deletable, restore, _), (mut paths, bytes, newest))| {
            paths.ssort();
            let info = kinds::info(kind);
            let note = if !deletable && kind != Kind::View {
                "戻し方（requirements.txt など）が見つからないので、このツールでは消しません"
            } else {
                info.note
            };
            Item { kind, level: info.level, lang: info.lang, title: info.title, note, restore, paths, bytes, newest, deletable, used_by: Vec::new(), shared: false }
        })
        .collect();
    items.ssort_by(|a, b| a.level.cmp(&b.level).then(b.bytes.cmp(&a.bytes)));
    items
}

#[derive(Serialize)]
pub struct Project {
    pub name: String,
    pub path: String,
    pub bytes: u64,
    /// 見つけた言語（Rust・Python・JS・C#・Java・Go）
    pub langs: Vec<&'static str>,
    pub rust: bool,
    pub rust_target: u64,
    pub node_modules: u64,
    pub git: u64,
    pub other: u64,
    pub newest: i64,
    pub items: Vec<Item>,
    /// 作業フォルダを小さくする設定の案内（大きい target があるのに設定が無いとき）
    pub advice: Option<Advice>,
}

#[derive(Serialize)]
pub struct Advice {
    pub cargo_toml: String,
    pub target_bytes: u64,
    /// [profile.dev] がまだ無いので、ツールから足せる
    pub can_append: bool,
}

/// 案内を出す target の大きさ
const ADVICE_MIN: u64 = 1024 * 1024 * 1024;

/// [profile.dev] の有無と、その中に debug の設定があるか
pub fn profile_dev_state(toml: &str) -> (bool, bool) {
    let mut section = String::new();
    let (mut has_section, mut has_debug) = (false, false);
    for line in toml.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            section = t.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            if section == "profile.dev" {
                has_section = true;
            }
            continue;
        }
        if section == "profile.dev" {
            if let Some(rest) = t.strip_prefix("debug") {
                if rest.trim_start().starts_with('=') {
                    has_debug = true;
                }
            }
        }
    }
    (has_section, has_debug)
}

fn advice_of(items: &[Item]) -> Option<Advice> {
    let mut best: Option<Advice> = None;
    for it in items.iter().filter(|i| i.kind == Kind::RustTarget && i.bytes >= ADVICE_MIN) {
        let cargo = Path::new(&it.paths[0]).parent()?.join("Cargo.toml");
        let Ok(txt) = fs::read_to_string(&cargo) else { continue };
        if !txt.contains("[package]") && !txt.contains("[workspace]") {
            continue;
        }
        let (has_section, has_debug) = profile_dev_state(&txt);
        if has_debug {
            continue;
        }
        if best.as_ref().is_none_or(|b| b.target_bytes < it.bytes) {
            best = Some(Advice { cargo_toml: cargo.display().to_string(), target_bytes: it.bytes, can_append: !has_section });
        }
    }
    best
}

#[derive(Serialize)]
pub struct ProjectsReply {
    pub dir: String,
    pub projects: Vec<Project>,
    /// 置き場の直下にあるファイル（フォルダに入っていないもの）
    pub loose_bytes: u64,
    pub seconds: f64,
}

pub fn list(dir: &Path) -> Result<ProjectsReply, String> {
    let started = std::time::Instant::now();
    let rd = fs::read_dir(dir).map_err(|e| format!("{} を開けません: {e}", dir.display()))?;
    let entries: Vec<_> = rd.flatten().collect();
    let loose_bytes = entries
        .iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum();
    let shared = shared_target(dir);
    let mut projects: Vec<Project> = entries
        .par_iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()))
        .map(|e| {
            let p = e.path();
            let t = tally_dir(&p, &e.file_name().to_string_lossy(), false);
            let items: Vec<Item> = items_of(t.hits)
                .into_iter()
                .map(|mut it| {
                    // target 以外の名前（target-slim など）は、何に使っているかの手がかりを探す
                    if it.kind == Kind::RustTarget {
                        if let Some(name) = Path::new(&it.paths[0]).file_name().map(|n| n.to_string_lossy().into_owned()) {
                            if !name.eq_ignore_ascii_case("target") {
                                it.shared = shared.as_ref().is_some_and(|s| *s == it.paths[0].to_lowercase());
                                // 置き場の直下にある作業フォルダは、ほかのプロジェクトのスクリプトも見る
                                let whole = Path::new(&it.paths[0]) == p;
                                if !it.shared {
                                    it.used_by = used_by(if whole { dir } else { &p }, &name);
                                }
                            }
                        }
                    }
                    it
                })
                .collect();
            Project {
                advice: advice_of(&items),
                name: e.file_name().to_string_lossy().into_owned(),
                path: p.display().to_string(),
                bytes: t.rust_target + t.node_modules + t.git + t.other,
                rust: t.langs.contains("Rust"),
                langs: t.langs.into_iter().collect(),
                rust_target: t.rust_target,
                node_modules: t.node_modules,
                git: t.git,
                other: t.other,
                newest: t.newest,
                items,
            }
        })
        .collect();
    projects.ssort_by(|a, b| b.bytes.cmp(&a.bytes));
    Ok(ProjectsReply { dir: dir.display().to_string(), projects, loose_bytes, seconds: started.elapsed().as_secs_f64() })
}
