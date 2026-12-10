//! 動いているプログラムの一覧（消す前の確かめに使う）
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;

pub struct Proc {
    pub pid: u32,
    pub name: String,
    /// exe の場所。権限が足りず読めないものは None
    pub path: Option<PathBuf>,
}

#[cfg(windows)]
pub fn list() -> Vec<Proc> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut pe = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut pe).is_ok();
        while ok {
            let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
            let name = String::from_utf16_lossy(&pe.szExeFile[..len]);
            let mut path = None;
            if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pe.th32ProcessID) {
                let mut buf = vec![0u16; 1024];
                let mut size = buf.len() as u32;
                if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size).is_ok() {
                    path = Some(PathBuf::from(String::from_utf16_lossy(&buf[..size as usize])));
                }
                let _ = CloseHandle(h);
            }
            out.push(Proc { pid: pe.th32ProcessID, name, path });
            ok = Process32NextW(snap, &mut pe).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

#[cfg(not(windows))]
pub fn list() -> Vec<Proc> {
    Vec::new()
}

// ---------- 消すのを止めたプロセス（画面で「閉じる」を出すため） ----------

#[derive(Serialize, Clone)]
pub struct Blocker {
    pub pid: u32,
    pub name: String,
    pub path: String,
}

static BLOCKERS: Mutex<Vec<Blocker>> = Mutex::new(Vec::new());

/// 消すのを止めたプロセスを覚える（後で get_blockers で画面に出す）
pub fn remember(list: &[&Proc]) {
    let mut b = BLOCKERS.lock().unwrap();
    for p in list {
        if !b.iter().any(|x| x.pid == p.pid) {
            b.push(Blocker {
                pid: p.pid,
                name: p.name.clone(),
                path: p.path.as_ref().map(|x| x.display().to_string()).unwrap_or_default(),
            });
        }
    }
}

/// 覚えているものを渡して空にする（まだ動いているものだけ）
pub fn take_blockers() -> Vec<Blocker> {
    let alive: Vec<u32> = list().iter().map(|p| p.pid).collect();
    let mut b = BLOCKERS.lock().unwrap();
    let out: Vec<Blocker> = b.drain(..).filter(|x| alive.contains(&x.pid)).collect();
    out
}

/// 画面に出したプロセスだけ閉じられる
static SHOWN: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());

pub fn mark_shown(list: &[Blocker]) {
    let mut s = SHOWN.lock().unwrap();
    s.clear();
    s.extend(list.iter().map(|b| (b.pid, b.name.clone())));
}

/// 閉じる。force が false なら「閉じて」と頼むだけ（保存の確認などが出せる）
pub fn close(pid: u32, force: bool) -> Result<(), String> {
    let name = SHOWN
        .lock()
        .unwrap()
        .iter()
        .find(|(p, _)| *p == pid)
        .map(|(_, n)| n.clone())
        .ok_or("画面に出したプロセスではありません")?;
    // 同じ番号が別のプログラムに使い回されていないか確かめる
    if !list().iter().any(|p| p.pid == pid && p.name.eq_ignore_ascii_case(&name)) {
        return Err(format!("{name} はもう閉じています"));
    }
    let mut c = std::process::Command::new("taskkill");
    c.args(["/PID", &pid.to_string(), "/T"]);
    if force {
        c.arg("/F");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // 黒い窓を出さない
    }
    let out = c.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{name} を閉じられませんでした。{}",
            if force { "管理者の権限が要るプログラムかもしれません" } else { "「強制的に閉じる」を試してください" }
        ))
    }
}
