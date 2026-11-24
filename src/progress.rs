//! 启动进度引擎：拉起 DSH、读观察者 jsonl、算四段进度、写 state.json（内存态）。

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tao::event_loop::EventLoopProxy;

use crate::win32;
use crate::UserEvent;

pub struct Options {
    pub dsh_exe: PathBuf,
    pub observer: Option<PathBuf>,
    pub demo: bool,
    pub log_path: PathBuf,
}

/// 网页端通过自定义协议轮询的那份 JSON，就存在这里。
pub struct Shared {
    pub json: Mutex<String>,
    pub finished: AtomicBool,
}

pub fn log_line(path: &Path, msg: &str) {
    let stamp = win32::now_hms();
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{stamp} {msg}");
    }
}

struct Observer {
    path: PathBuf,
    offset: u64,
    total: i64,
    active: i64,
    seen: bool,
    last_change: Instant,
}

impl Observer {
    fn new(path: Option<PathBuf>) -> Self {
        let path = path.unwrap_or_default();
        // 从当前末尾开始读：只关心本轮启动新写的事件，历史轮次一律跳过。
        let offset = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Self {
            path,
            offset,
            total: 0,
            active: 0,
            seen: false,
            last_change: Instant::now(),
        }
    }

    fn poll(&mut self) {
        if !self.seen {
            if self.path.as_os_str().is_empty() || !self.path.exists() {
                return;
            }
            self.seen = true;
            self.last_change = Instant::now();
        }
        let Ok(mut f) = File::open(&self.path) else { return };
        let Ok(len) = f.metadata().map(|m| m.len()) else { return };
        if len < self.offset {
            // 文件被新一轮启动重建
            self.offset = 0;
            self.total = 0;
            self.active = 0;
        }
        if len == self.offset {
            return;
        }
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut buf = String::new();
        if f.read_to_string(&mut buf).is_err() {
            return;
        }
        let last_nl = buf.rfind('\n').map(|i| i + 1).unwrap_or(0);
        self.offset += last_nl as u64;
        for line in buf[..last_nl].lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            match v["type"].as_str() {
                Some("progress") => {
                    if let Some(t) = v["total"].as_i64() {
                        if t != self.total {
                            self.total = t;
                            self.last_change = Instant::now();
                        }
                    }
                    if let Some(a) = v["active"].as_i64() {
                        if a != self.active {
                            self.active = a;
                            self.last_change = Instant::now();
                        }
                    }
                }
                Some("mount") => {
                    self.last_change = Instant::now();
                }
                _ => {}
            }
        }
    }
}

/// launcher.log 按「boot start」切分，只保留最近 keep 轮。
pub fn trim_log(path: &Path, keep: usize) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains("boot start"))
        .map(|(i, _)| i)
        .collect();
    if starts.len() <= keep {
        return;
    }
    let cut = starts[starts.len() - keep];
    let mut kept = lines[cut..].join("\n");
    kept.push('\n');
    let _ = std::fs::write(path, kept);
}

/// 只保留最近 keep 轮的记录（按 mount 切），避免跨轮无限增长。
fn trim_observer(path: &Path, keep: usize) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let mounts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains("\"type\":\"mount\""))
        .map(|(i, _)| i)
        .collect();
    if mounts.len() <= keep {
        return;
    }
    let cut = mounts[mounts.len() - keep];
    let mut kept = lines[cut..].join("\n");
    kept.push('\n');
    let _ = std::fs::write(path, kept);
}

/// 盯住 stdout 文件里的 `dsh web:` 就绪行。用文件而不是管道，避免启动器退出后 EPIPE。
fn watch_ready(path: &Path, ready: Arc<AtomicBool>, log: PathBuf) {
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut offset = 0u64;
    loop {
        if ready.load(Ordering::SeqCst) || Instant::now() > deadline {
            return;
        }
        if let Ok(mut f) = File::open(path) {
            if let Ok(len) = f.metadata().map(|m| m.len()) {
                if len > offset && f.seek(SeekFrom::Start(offset)).is_ok() {
                    let mut buf = String::new();
                    if f.read_to_string(&mut buf).is_ok() {
                        let complete = buf.rfind('\n').map(|i| i + 1).unwrap_or(0);
                        for line in buf[..complete].lines() {
                            if line.contains("dsh web:") {
                                log_line(&log, &format!("host ready: {line}"));
                                ready.store(true, Ordering::SeqCst);
                                return;
                            }
                        }
                        offset += complete as u64;
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(120));
    }
}

/// 启动完成的标记：写在观察者 jsonl 同目录，插件看到它满 30 秒就静默。
fn write_launch_marker(opts: &Options, elapsed: f64) {
    let Some(obs) = opts.observer.as_deref() else {
        return;
    };
    let Some(dir) = obs.parent() else {
        return;
    };
    let marker = dir.join("launch-complete.json");
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let body = format!("{{\"at\":{at},\"elapsed\":{elapsed:.2}}}");
    match std::fs::write(&marker, body) {
        Ok(()) => log_line(
            &opts.log_path,
            &format!("launch-complete marker: {}", marker.display()),
        ),
        Err(e) => log_line(&opts.log_path, &format!("launch-complete marker failed: {e}")),
    }
}

pub fn run(opts: Options, shared: Arc<Shared>, proxy: EventLoopProxy<UserEvent>) {
    if let Err(e) = run_inner(&opts, &shared) {
        log_line(&opts.log_path, &format!("FATAL {e}"));
        shared.finished.store(true, Ordering::SeqCst);
        win32::error_box(&e, "DeepSeek Harness 启动失败");
    }
    shared.finished.store(true, Ordering::SeqCst);
    let _ = proxy.send_event(UserEvent::Done);
}

fn run_inner(opts: &Options, shared: &Arc<Shared>) -> Result<(), String> {
    let t0 = Instant::now();
    log_line(&opts.log_path, "engine start");
    log_line(
        &opts.log_path,
        &format!(
            "observer: {}",
            opts.observer
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "none".to_string())
        ),
    );

    // 已有实例：不重复启动，直接把旧窗口唤到前台，然后收工。
    if !opts.demo {
        let snap = win32::snapshot();
        if let Some(pid) = win32::dsh_running(&snap) {
            log_line(
                &opts.log_path,
                &format!("existing instance pid={pid}, activate via dsh://open"),
            );
            let ok = win32::open_dsh_protocol();
            log_line(&opts.log_path, &format!("dsh://open -> {ok}"));
            return Ok(());
        }
    }

    let mut child: Option<Child> = None;
    let ready = Arc::new(AtomicBool::new(false));
    if !opts.demo {
        // 关键：stdout/stderr 一律重定向到文件，绝不留管道。
        // 启动器退出后若还握着管道读端，DSH 下一次写 stdout 就是 EPIPE，
        // Electron 主进程会弹 "A JavaScript error occurred in the main process"。
        let out_path = opts.log_path.with_file_name("dsh-stdout.txt");
        let err_path = opts.log_path.with_file_name("dsh-stderr.txt");
        let out = File::create(&out_path)
            .map_err(|e| format!("无法创建 {}：{e}", out_path.display()))?;
        let errf = File::create(&err_path)
            .map_err(|e| format!("无法创建 {}：{e}", err_path.display()))?;

        let mut cmd = Command::new(&opts.dsh_exe);
        cmd.stdout(Stdio::from(out))
            .stderr(Stdio::from(errf))
            .stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let c = cmd
            .spawn()
            .map_err(|e| format!("无法启动 {}：{e}", opts.dsh_exe.display()))?;
        log_line(&opts.log_path, &format!("dsh spawned pid={}", c.id()));

        let ready_flag = ready.clone();
        let log_path = opts.log_path.clone();
        let stdout_path = out_path.clone();
        thread::spawn(move || watch_ready(&stdout_path, ready_flag, log_path));
        child = Some(c);
    }

    let root_pid = child.as_ref().map(|c| c.id()).unwrap_or(0);
    if let Some(p) = opts.observer.as_deref() {
        trim_observer(p, 10);
    }
    let mut observer = Observer::new(opts.observer.clone());
    let mut members: Vec<win32::ProcEntry> = Vec::new();
    let mut last_visible = false;
    let mut visible_since: Option<Instant> = None;
    let mut tick: u32 = 0;
    let mut phase: u8 = 1;
    let mut shown_pct = 0.0f64;
    let mut last_active = 0i64;
    let mut stall_since = Instant::now();
    // 四段的分界时刻（秒），收尾时写一行汇总
    let mut t_phase2 = 0.0f64;
    let mut t_phase3 = 0.0f64;
    let mut t_phase4 = 0.0f64;
    let mut peak_mem = 0u64;

    loop {
        let elapsed = t0.elapsed().as_secs_f64();

        if opts.demo {
            let pct = (elapsed / 10.0 * 100.0).min(100.0);
            let kind = if pct < 37.0 {
                "加载引擎"
            } else if pct < 54.0 {
                "加载插件"
            } else if pct < 91.0 {
                "加载服务"
            } else {
                "呈现界面"
            };
            let state = serde_json::json!({
                "pct": pct,
                "stage": if pct >= 100.0 { "准备就绪" } else { "演示模式" },
                "detail": format!("演示 · {:.1}s", elapsed),
                "type": kind,
                "elapsed": elapsed,
                "ready": pct >= 100.0,
            });
            *shared.json.lock().unwrap() = state.to_string();
            if pct >= 100.0 {
                thread::sleep(Duration::from_millis(400));
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
            continue;
        }

        // 每 3 拍（约 360ms）刷一次进程快照，其余拍子只读观察者，主循环保持轻。
        tick = tick.wrapping_add(1);
        if tick % 3 == 1 {
            let snap = win32::snapshot();
            members = win32::tree(&snap, root_pid);
            let pids: HashSet<u32> = members.iter().map(|p| p.pid).collect();
            last_visible = !pids.is_empty() && win32::visible_window_for(&pids);
            if last_visible {
                visible_since.get_or_insert_with(Instant::now);
            } else {
                visible_since = None;
            }
        }

        observer.poll();

        let mem_mb: u64 = members.iter().map(|p| p.mem).sum::<u64>() / (1024 * 1024);
        if mem_mb > peak_mem {
            peak_mem = mem_mb;
        }
        let procs = members.len();
        let services = members
            .iter()
            .filter(|p| {
                let n = p.name.to_lowercase();
                n != "deepseek harness.exe" && n != "conhost.exe" && n != "dllhost.exe"
            })
            .count();
        let is_ready = ready.load(Ordering::SeqCst);

        // 阶段推进
        if phase == 1 && observer.seen && observer.total > 0 {
            phase = 2;
            stall_since = Instant::now();
            t_phase2 = t0.elapsed().as_secs_f64();
            log_line(
                &opts.log_path,
                &format!("phase2 plugins at {:.2}s", t_phase2),
            );
        }
        if phase == 2 {
            if observer.active != last_active {
                last_active = observer.active;
                stall_since = Instant::now();
            }
            let stalled = stall_since.elapsed() > Duration::from_millis(1500);
            let complete = observer.total > 0 && observer.active >= observer.total - 4;
            if stalled || complete {
                phase = 3;
                t_phase3 = t0.elapsed().as_secs_f64();
                log_line(
                    &opts.log_path,
                    &format!(
                        "phase3 services at {:.2}s (active {}/{})",
                        t_phase3, observer.active, observer.total
                    ),
                );
            }
        }
        if phase == 3 && is_ready {
            phase = 4;
            t_phase4 = t0.elapsed().as_secs_f64();
            log_line(
                &opts.log_path,
                &format!("phase4 ready at {:.2}s", t_phase4),
            );
        }

        let raw_pct = match phase {
            1 => (37.0 * (procs as f64 / 6.0)).min(36.5),
            2 => {
                let ratio = if observer.total > 0 {
                    observer.active as f64 / observer.total as f64
                } else {
                    0.0
                };
                37.0 + 17.0 * ratio.clamp(0.0, 1.0)
            }
            3 => 54.0 + 37.0 * ((services as f64) / 16.0).clamp(0.0, 1.0),
            _ => {
                if last_visible {
                    100.0
                } else {
                    91.0 + 9.0 * (visible_since.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0) / 2.0).min(1.0)
                }
            }
        };
        // 进度只许前进：阶段②的分母（总 fiber 数）会边加载边涨，
        // 阶段③的服务进程数也会因为进程退出而变小——原始值都可能回退。
        shown_pct = shown_pct.max(raw_pct);
        let pct = shown_pct;

        let kind = match phase {
            1 => "加载引擎",
            2 => "加载插件",
            3 => "加载服务",
            _ => "呈现界面",
        };
        let stage = match phase {
            1 => "启动引擎",
            2 => "加载插件",
            3 => "加载服务",
            _ => "呈现界面",
        };
        let mut detail = format!("进程 {procs} · 内存 {mem_mb}MB");
        if phase >= 2 {
            detail = format!("已激活 {} / {} · {detail}", observer.active, observer.total);
        }
        if phase >= 3 {
            detail = format!("{detail} · 服务 {services}");
        }

        let state = serde_json::json!({
            "pct": pct,
            "stage": stage,
            "detail": detail,
            "type": kind,
            "elapsed": elapsed,
            "ready": last_visible && phase == 4,
        });
        *shared.json.lock().unwrap() = state.to_string();

        if last_visible && phase == 4 {
            log_line(
                &opts.log_path,
                &format!("window visible at {:.2}s, closing splash", elapsed),
            );
            write_launch_marker(opts, elapsed);
            log_line(
                &opts.log_path,
                &format!(
                    "summary total={elapsed:.2}s engine={:.2} plugins={:.2} services={:.2} present={:.2} peak_mem={peak_mem}MB procs={procs}",
                    t_phase2,
                    (t_phase3 - t_phase2).max(0.0),
                    (t_phase4 - t_phase3).max(0.0),
                    (elapsed - t_phase4).max(0.0),
                ),
            );
            thread::sleep(Duration::from_millis(500));
            return Ok(());
        }

        if let Some(c) = child.as_mut() {
            if let Ok(Some(status)) = c.try_wait() {
                if !last_visible {
                    return Err(format!(
                        "DeepSeek Harness 在窗口出现前退出了（exit code {}）。\n日志：{}",
                        status.code().unwrap_or(-1),
                        opts.log_path.display()
                    ));
                }
            }
        }

        if elapsed > 180.0 {
            return Err(format!(
                "等待 180 秒仍未出现主窗口。\n日志：{}",
                opts.log_path.display()
            ));
        }

        thread::sleep(Duration::from_millis(120));
    }
}