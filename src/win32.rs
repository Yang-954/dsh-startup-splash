//! 最小 Win32 封装：进程快照 / 进程树 / CPU / 窗口探测 / 对话框 / 协议唤起。
//!
//! 只做启动器需要的那几件事，不引任何第三方封装。

use std::collections::{HashMap, HashSet};

use windows::core::{w, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible, MessageBoxW, MB_ICONERROR, MB_OK,
    SW_SHOWNORMAL,
};

const DSH_EXE_NAME: &str = "deepseek harness.exe";

#[derive(Clone, Debug)]
pub struct ProcEntry {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub created: u64,
    pub cpu: f64,
    pub mem: u64,
}

/// 一次进程快照，附带 CPU 时间与内存。单次约 1~3 ms。
pub fn snapshot() -> Vec<ProcEntry> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let name = String::from_utf16_lossy(&entry.szExeFile)
                    .trim_end_matches('\0')
                    .to_string();
                let (created, cpu, mem) = process_stats(entry.th32ProcessID);
                out.push(ProcEntry {
                    pid: entry.th32ProcessID,
                    ppid: entry.th32ParentProcessID,
                    name,
                    created,
                    cpu,
                    mem,
                });
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

unsafe fn process_stats(pid: u32) -> (u64, f64, u64) {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (0, 0.0, 0);
        };
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let mut cpu = 0.0;
        let mut created_u64 = 0;
        if GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user).is_ok() {
            created_u64 = filetime_to_u64(created);
            cpu = (filetime_to_u64(kernel) + filetime_to_u64(user)) as f64 / 10_000_000.0;
        }
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut mem = 0u64;
        if K32GetProcessMemoryInfo(handle, &mut counters, counters.cb).as_bool() {
            mem = counters.WorkingSetSize as u64;
        }
        let _ = CloseHandle(handle);
        (created_u64, cpu, mem)
    }
}

fn filetime_to_u64(t: FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

/// 从 root 出发构树。父进程创建时间必须早于子进程，否则视为 pid 复用产生的假边。
pub fn tree(snap: &[ProcEntry], root: u32) -> Vec<ProcEntry> {
    let by_pid: HashMap<u32, &ProcEntry> = snap.iter().map(|p| (p.pid, p)).collect();
    let mut children: HashMap<u32, Vec<&ProcEntry>> = HashMap::new();
    for p in snap {
        // 创建时间为 0 说明没权限读到，退回「凭 ppid 认亲」，但仍要求父存在。
        let plausible = match by_pid.get(&p.ppid) {
            Some(parent) => p.created == 0 || parent.created == 0 || parent.created <= p.created,
            None => false,
        };
        if plausible {
            children.entry(p.ppid).or_default().push(p);
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut queue = vec![root];
    while let Some(pid) = queue.pop() {
        if let Some(list) = children.get(&pid) {
            for child in list {
                if seen.insert(child.pid) {
                    out.push((*child).clone());
                    queue.push(child.pid);
                }
            }
        }
        if let Some(seed) = by_pid.get(&pid) {
            if seen.insert(seed.pid) {
                out.push((*seed).clone());
            }
        }
    }
    out
}

/// 是否已有 DSH 在运行（只看主进程名，子进程同名也算，反正守卫在启动前）。
pub fn dsh_running(snap: &[ProcEntry]) -> Option<u32> {
    snap.iter()
        .find(|p| p.name.to_lowercase() == DSH_EXE_NAME)
        .map(|p| p.pid)
}

/// 进程里是否已经出现可见的顶层窗口（用于判定「呈现界面」）。
pub fn visible_window_for(pids: &HashSet<u32>) -> bool {
    struct Ctx {
        pids: HashSet<u32>,
        found: bool,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let ctx = &mut *(lparam.0 as *mut Ctx);
            if IsWindowVisible(hwnd).as_bool() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if ctx.pids.contains(&pid) {
                    ctx.found = true;
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
    }
    let mut ctx = Ctx {
        pids: pids.clone(),
        found: false,
    };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

pub fn now_hms() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

pub fn error_box(text: &str, caption: &str) {
    let text: HSTRING = text.into();
    let caption: HSTRING = caption.into();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// 唤起已运行的实例（DSH 注册了 dsh:// 协议）。
pub fn open_dsh_protocol() -> bool {
    unsafe {
        let r = ShellExecuteW(
            None,
            w!("open"),
            w!("dsh://open"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        (r.0 as isize) > 32
    }
}