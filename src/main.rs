#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! dsh-startup-splash-rs —— DeepSeek Harness 的 Rust 启动器。
//!
//! 与 PowerShell 版同脸不同引擎：窗口先出（无控制台、无边框），
//! 进度由观察者插件的 observer.jsonl + 进程树 + 宿主 stdout 真实驱动。

mod progress;
mod win32;

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::windows::WindowBuilderExtWindows;
use tao::window::WindowBuilder;
use wry::http::{header::CONTENT_TYPE, Request, Response};
use wry::WebViewBuilder;

use progress::{Options, Shared};

pub enum UserEvent {
    Done,
}

fn main() {
    if let Err(e) = run() {
        win32::error_box(&e, "DeepSeek Harness 启动器");
        std::process::exit(1);
    }
}

struct Args {
    demo: bool,
    exe: Option<PathBuf>,
    ui: Option<PathBuf>,
    observer: Option<PathBuf>,
    base: Option<PathBuf>,
}

fn parse_args() -> Args {
    let mut a = Args {
        demo: false,
        exe: None,
        ui: None,
        observer: None,
        base: None,
    };
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--demo" => a.demo = true,
            "--exe" if i + 1 < argv.len() => {
                i += 1;
                a.exe = Some(PathBuf::from(&argv[i]));
            }
            "--ui" if i + 1 < argv.len() => {
                i += 1;
                a.ui = Some(PathBuf::from(&argv[i]));
            }
            "--observer" if i + 1 < argv.len() => {
                i += 1;
                a.observer = Some(PathBuf::from(&argv[i]));
            }
            "--base" if i + 1 < argv.len() => {
                i += 1;
                a.base = Some(PathBuf::from(&argv[i]));
            }
            _ => {}
        }
        i += 1;
    }
    a
}

const MANIFEST_DIR: &str = env!("CARGO_MANIFEST_DIR");

/// 基准目录：`--base` > exe 旁边（存在 ui/index.html）> 编译期项目目录。
/// 前者让 exe 可以整体拷走，后者保证 `cargo run` 期间日志仍在项目里。
fn resolve_base(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        return p;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("ui").join("index.html").exists() {
                return dir.to_path_buf();
            }
        }
    }
    PathBuf::from(MANIFEST_DIR)
}

fn resolve_ui(base: &Path, explicit: Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        return p;
    }
    let beside = base.join("ui");
    if beside.join("index.html").exists() {
        return beside;
    }
    PathBuf::from(MANIFEST_DIR).join("ui")
}

fn resolve_observer(base: &Path, explicit: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p);
    }
    for cand in [
        // 合并后的主路径：项目根下的 runtime\observer.jsonl
        base.join("runtime").join("observer.jsonl"),
        // 兼容旧布局：启动器与 dsh-startup-splash 平级时
        base.join("..")
            .join("dsh-startup-splash")
            .join("runtime")
            .join("observer.jsonl"),
        PathBuf::from(MANIFEST_DIR)
            .join("runtime")
            .join("observer.jsonl"),
    ] {
        if cand.exists() {
            return Some(cand);
        }
    }
    None
}

fn default_dsh_exe() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("DSH_EXE") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    let local = std::env::var("LOCALAPPDATA").ok()?;
    let p = PathBuf::from(local)
        .join("Programs")
        .join("DeepSeek Harness")
        .join("DeepSeek Harness.exe");
    if p.exists() { Some(p) } else { None }
}

fn run() -> Result<(), String> {
    let args = parse_args();
    let base = resolve_base(args.base.clone());
    let log_path = base.join("launcher.log");
    progress::log_line(&log_path, "boot start");
    // 先写本轮标记再裁剪：保证「保留最近 10 轮（含本轮）」。
    progress::trim_log(&log_path, 10);
    let ui_dir = resolve_ui(&base, args.ui.clone());
    let observer = resolve_observer(&base, args.observer.clone());
    progress::log_line(&log_path, &format!("base dir: {}", base.display()));

    let dsh_exe = if args.demo {
        PathBuf::new()
    } else {
        args.exe
            .or_else(default_dsh_exe)
            .ok_or_else(|| "找不到 DeepSeek Harness.exe，请用 --exe 指定路径".to_string())?
    };

    if !ui_dir.join("index.html").exists() {
        return Err(format!("找不到界面文件：{}", ui_dir.join("index.html").display()));
    }

    let shared = Arc::new(Shared {
        json: std::sync::Mutex::new(String::from("{}")),
        finished: std::sync::atomic::AtomicBool::new(false),
    });

    // 已有实例：不建窗、不启动，直接把旧窗口唤到前台。
    if !args.demo {
        let snap = win32::snapshot();
        if let Some(pid) = win32::dsh_running(&snap) {
            progress::log_line(&log_path, &format!("existing instance pid={pid}"));
            let ok = win32::open_dsh_protocol();
            progress::log_line(&log_path, &format!("activate dsh://open -> {ok}"));
            return Ok(());
        }
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event()
        .build();
    let window = WindowBuilder::new()
        .with_title("DeepSeek Harness")
        .with_decorations(false)
        .with_resizable(false)
        .with_maximizable(false)
        .with_minimizable(false)
        .with_inner_size(LogicalSize::new(800.0, 480.0))
        .with_undecorated_shadow(true)
        .build(&event_loop)
        .map_err(|e| format!("创建窗口失败：{e}"))?;

    if let Some(monitor) = window.primary_monitor() {
        let ms = monitor.size();
        let ws = window.outer_size();
        let x = (ms.width.saturating_sub(ws.width) / 2) as i32;
        let y = ((ms.height as f64 * 0.42) as u32).saturating_sub(ws.height / 2) as i32;
        window.set_outer_position(PhysicalPosition::new(x, y));
    }

    let ui = ui_dir.clone();
    let shared_web = shared.clone();
    let log_web = log_path.clone();
    let webview = WebViewBuilder::new()
        .with_custom_protocol(
            "dshsplash".into(),
            move |_id, req| serve(&ui, &shared_web, &log_web, req),
        )
        .with_url("dshsplash://localhost/index.html")
        .build(&window)
        .map_err(|e| format!("创建 WebView 失败：{e}"))?;
    progress::log_line(&log_path, "webview built");

    let proxy = event_loop.create_proxy();
    let engine_shared = shared.clone();
    let opts = Options {
        dsh_exe,
        observer,
        demo: args.demo,
        log_path: log_path.clone(),
    };
    std::thread::spawn(move || progress::run(opts, engine_shared, proxy));

    progress::log_line(&log_path, "launcher start");

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
                std::process::exit(0);
            }
            Event::UserEvent(UserEvent::Done) => {
                if shared.finished.load(Ordering::SeqCst) {
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
        let _ = &webview;
    });
}

fn mime_for(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn serve(
    ui_dir: &Path,
    shared: &Arc<Shared>,
    log_path: &Path,
    req: Request<Vec<u8>>,
) -> Response<Cow<'static, [u8]>> {
    use std::sync::atomic::AtomicBool;
    static FIRST_UI: AtomicBool = AtomicBool::new(true);
    static FIRST_STATE: AtomicBool = AtomicBool::new(true);

    let path = req.uri().path().trim_start_matches('/');
    if path == "state.json" {
        if FIRST_STATE.swap(false, Ordering::SeqCst) {
            progress::log_line(log_path, "page started polling state.json");
        }
        let body = shared.json.lock().unwrap().clone();
        return Response::builder()
            .header(CONTENT_TYPE, "application/json; charset=utf-8")
            .header("cache-control", "no-store")
            .body(Cow::Owned(body.into_bytes()))
            .unwrap();
    }
    let name = if path.is_empty() { "index.html" } else { path };
    if name == "index.html" && FIRST_UI.swap(false, Ordering::SeqCst) {
        progress::log_line(log_path, "splash page served");
    }
    let file = ui_dir.join(name);
    match std::fs::read(&file) {
        Ok(bytes) => Response::builder()
            .header(CONTENT_TYPE, mime_for(name))
            .header("cache-control", "no-store")
            .body(Cow::Owned(bytes))
            .unwrap(),
        Err(_) => Response::builder()
            .status(404)
            .body(Cow::Owned(Vec::new()))
            .unwrap(),
    }
}