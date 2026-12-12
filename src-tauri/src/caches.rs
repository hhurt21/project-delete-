//! 全プロジェクト共通のキャッシュ（Cargo・pip・npm・Nuitka など）
#[allow(unused_imports)]
use crate::ssort::SSort;
use crate::fsops::measure;
use crate::kinds::Level;
use rayon::prelude::*;
use serde::Serialize;
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Copy)]
enum Base {
    /// %CARGO_HOME%（無ければ %USERPROFILE%\.cargo）
    CargoHome,
    /// %LOCALAPPDATA%
    Local,
    /// %USERPROFILE%
    Home,
}

pub struct CacheDef {
    pub key: &'static str,
    pub tool: &'static str,
    base: Base,
    rel: &'static str,
    pub title: &'static str,
    note: &'static str,
    level: Level,
    /// これが動いている間は消さない（exe の名前）
    procs: &'static [&'static str],
}

const CARGO: &[&str] = &["cargo.exe", "rustc.exe"];

const CACHES: &[CacheDef] = &[
    CacheDef {
        key: "cargo-registry-src",
        tool: "Rust（Cargo）",
        base: Base::CargoHome,
        rel: "registry\\src",
        title: "展開した部品のソース",
        note: "ダウンロード済みの部品を広げたもの。消しても、次のビルドで手元の圧縮ファイルから自動で戻ります（ネットは要りません）",
        level: Level::Safe,
        procs: CARGO,
    },
    CacheDef {
        key: "cargo-git-checkouts",
        tool: "Rust（Cargo）",
        base: Base::CargoHome,
        rel: "git\\checkouts",
        title: "Git から取った部品の展開",
        note: "Git から取った部品を広げたもの。消しても、次のビルドで手元から自動で戻ります（ネットは要りません）",
        level: Level::Safe,
        procs: CARGO,
    },
    CacheDef {
        key: "cargo-registry-cache",
        tool: "Rust（Cargo）",
        base: Base::CargoHome,
        rel: "registry\\cache",
        title: "ダウンロードした部品（.crate）",
        note: "消すと、次のビルドでネットからダウンロードし直します。ネットが無いとビルドできなくなります",
        level: Level::Rebuild,
        procs: CARGO,
    },
    CacheDef {
        key: "cargo-git-db",
        tool: "Rust（Cargo）",
        base: Base::CargoHome,
        rel: "git\\db",
        title: "Git から取った部品の元",
        note: "消すと、次のビルドでネットからダウンロードし直します。ネットが無いとビルドできなくなります",
        level: Level::Rebuild,
        procs: CARGO,
    },
    CacheDef {
        key: "pip",
        tool: "Python（pip）",
        base: Base::Local,
        rel: "pip\\Cache",
        title: "pip の控え",
        note: "pip で入れた部品の控えです。消しても困りません。次に同じ部品を入れるときに、ダウンロードし直すだけです",
        level: Level::Safe,
        procs: &["pip.exe", "pip3.exe"],
    },
    CacheDef {
        key: "uv",
        tool: "Python（uv）",
        base: Base::Local,
        rel: "uv\\cache",
        title: "uv の控え",
        note: "uv で入れた部品の控えです。消しても困りません。uv で作った .venv が同じファイルを指していることがあり、そのぶんは空きません",
        level: Level::Safe,
        procs: &["uv.exe"],
    },
    CacheDef {
        key: "pyinstaller",
        tool: "Python（PyInstaller）",
        base: Base::Local,
        rel: "pyinstaller",
        title: "PyInstaller の控え",
        note: "exe 作りの控えです。消しても、次の exe 作りで作り直します",
        level: Level::Safe,
        procs: &["pyinstaller.exe"],
    },
    CacheDef {
        key: "nuitka",
        tool: "Python（Nuitka）",
        base: Base::Local,
        rel: "Nuitka\\Nuitka\\Cache",
        title: "Nuitka の控え",
        note: "Nuitka がダウンロードしたコンパイラーと、コンパイル結果の控えです。消すと、次の exe 作りでダウンロードとコンパイルを全部やり直すので、とても時間がかかり、PC が重くなります",
        level: Level::Rebuild,
        procs: &[],
    },
    CacheDef {
        key: "npm",
        tool: "JS（npm）",
        base: Base::Local,
        rel: "npm-cache",
        title: "npm の控え",
        note: "npm の控えです。消しても困りません。次の npm install でダウンロードし直すだけです",
        level: Level::Safe,
        procs: &[],
    },
    CacheDef {
        key: "yarn",
        tool: "JS（yarn）",
        base: Base::Local,
        rel: "Yarn\\Cache",
        title: "yarn の控え",
        note: "yarn の控えです。消しても困りません。次の yarn install でダウンロードし直すだけです",
        level: Level::Safe,
        procs: &[],
    },
    CacheDef {
        key: "pnpm",
        tool: "JS（pnpm）",
        base: Base::Local,
        rel: "pnpm\\store",
        title: "pnpm の部品置き場",
        note: "pnpm で入れた node_modules は、ここと同じファイルを指しています。消すと、次の pnpm install でダウンロードし直します",
        level: Level::Rebuild,
        procs: &[],
    },
    CacheDef {
        key: "playwright",
        tool: "JS（Playwright）",
        base: Base::Local,
        rel: "ms-playwright",
        title: "Playwright のブラウザー",
        note: "Playwright が使うブラウザーです。消すと、使う前に npx playwright install で入れ直す必要があります（ネットが要ります）",
        level: Level::Rebuild,
        procs: &[],
    },
    CacheDef {
        key: "go-build",
        tool: "Go",
        base: Base::Local,
        rel: "go-build",
        title: "Go のビルドの控え",
        note: "「go clean -cache」と同じです。消しても、次のビルドで作り直します",
        level: Level::Safe,
        procs: &["go.exe"],
    },
    CacheDef {
        key: "go-mod",
        tool: "Go",
        base: Base::Home,
        rel: "go\\pkg\\mod",
        title: "Go の部品置き場",
        note: "「go clean -modcache」と同じです。消すと、次のビルドでダウンロードし直します",
        level: Level::Rebuild,
        procs: &["go.exe"],
    },
    CacheDef {
        key: "gradle",
        tool: "Java（Gradle）",
        base: Base::Home,
        rel: ".gradle\\caches",
        title: "Gradle の控え",
        note: "消すと、次のビルドで部品をダウンロードし直します",
        level: Level::Rebuild,
        procs: &["java.exe"],
    },
    CacheDef {
        key: "nuget",
        tool: "C#（NuGet）",
        base: Base::Home,
        rel: ".nuget\\packages",
        title: "NuGet の部品置き場",
        note: "消すと、次の dotnet restore でダウンロードし直します",
        level: Level::Rebuild,
        procs: &["dotnet.exe"],
    },
    CacheDef {
        key: "huggingface",
        tool: "AI（Hugging Face）",
        base: Base::Home,
        rel: ".cache\\huggingface",
        title: "AI のモデルの置き場",
        note: "ダウンロードした AI のモデルです。消すと、使うときにまたダウンロードします（数 GB になることがあります）。ネットが無いと、その AI は動きません",
        level: Level::Rebuild,
        procs: &[],
    },
];

fn env_dir(name: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_default()
}

pub fn cargo_home() -> PathBuf {
    std::env::var_os("CARGO_HOME").map(PathBuf::from).unwrap_or_else(|| env_dir("USERPROFILE").join(".cargo"))
}

fn path_of(def: &CacheDef) -> PathBuf {
    let base = match def.base {
        Base::CargoHome => cargo_home(),
        Base::Local => env_dir("LOCALAPPDATA"),
        Base::Home => env_dir("USERPROFILE"),
    };
    base.join(def.rel)
}

#[derive(Serialize)]
pub struct CacheInfo {
    key: &'static str,
    tool: &'static str,
    title: &'static str,
    note: &'static str,
    level: Level,
    path: String,
    bytes: u64,
}

/// ある置き場だけを、大きい順に
pub fn list() -> Vec<CacheInfo> {
    let mut out: Vec<CacheInfo> = CACHES
        .par_iter()
        .filter_map(|c| {
            let p = path_of(c);
            if !p.is_dir() {
                return None;
            }
            Some(CacheInfo {
                key: c.key,
                tool: c.tool,
                title: c.title,
                note: c.note,
                level: c.level,
                path: p.display().to_string(),
                bytes: measure(&p).bytes,
            })
        })
        // 小さすぎるものは出さない（消しても変わらない）
        .filter(|c| c.bytes >= 1024 * 1024)
        .collect();
    out.ssort_by(|a, b| a.level.cmp(&b.level).then(b.bytes.cmp(&a.bytes)));
    out
}

pub fn find(key: &str) -> Option<(&'static CacheDef, PathBuf)> {
    CACHES.iter().find(|c| c.key == key).map(|c| (c, path_of(c)))
}

/// 消してはいけない理由（無ければ None）
pub fn busy_reason(def: &CacheDef, dir: &std::path::Path) -> Option<String> {
    if let Some(why) = crate::running_under(dir) {
        return Some(why);
    }
    let all = crate::procs::list();
    let hit: Vec<&crate::procs::Proc> =
        all.iter().filter(|p| def.procs.iter().any(|x| p.name.eq_ignore_ascii_case(x))).collect();
    crate::procs::remember(&hit);
    let mut running: Vec<String> = hit.iter().map(|p| p.name.clone()).collect();
    running.ssort();
    running.dedup();
    if !running.is_empty() {
        return Some(format!("{} が動いています。終わってからもう一度押してください", running.join("、")));
    }
    if matches!(def.base, Base::CargoHome) {
        if let Ok(f) = fs::OpenOptions::new().read(true).write(true).open(cargo_home().join(".package-cache")) {
            if let Err(fs::TryLockError::WouldBlock) = f.try_lock() {
                return Some("cargo がダウンロード置き場を使っています。終わってからもう一度押してください".into());
            }
        }
    }
    None
}

/// 自動そうじで消してよいもの（「安全」だけ）
pub fn safe_defs() -> Vec<(&'static CacheDef, PathBuf)> {
    CACHES.iter().filter(|c| c.level == Level::Safe).map(|c| (c, path_of(c))).collect()
}
