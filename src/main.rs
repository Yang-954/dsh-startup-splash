#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! dsh-startup-splash-rs —— DeepSeek Harness 的 Rust 启动器。
//!
//! 与 PowerShell 版同脸不同引擎：窗口先出（无控制台、无边框），
//! 进度由观察者插件的 observer.jsonl + 进程树 + 宿主 stdout 真实驱动。

mod assets;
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

/// 基准目录：日志、stdout/stderr 的落点。
///
/// 解析顺序：`--base` > exe 旁边 > 运行期工程根目录 > 编译期目录 > 用户目录兜底。
///
/// **为什么不能只认编译期目录**：旧实现把「exe 在 `target\` 下」一律当成 cargo
/// 产物，回退到编译期 `CARGO_MANIFEST_DIR`。工程一旦搬家（改名/移动），那条路径
/// 就失效了，而日志目录又必须是 `base\dsh-stdout.txt`——目录不存在，
/// `File::create` 直接报 `os error 3`，启动器弹「无法创建 …：系统找不到指定的路径」。
///
/// 现在的规则：
///   * exe 不在 `target\` 下 → exe 所在目录（便携部署，拷到哪日志跟到哪）；
///   * exe 在 `target\<profile>\` 下 → 上两级取**运行期**工程根目录，
///     目录搬家后依然正确；
///   * 再不行才用编译期目录，且必须能建出来；
///   * 兜底 `%LOCALAPPDATA%\dsh-startup-splash`——日志永远有地方落，
///     绝不因为「日志目录不存在」就让整个启动失败。
fn resolve_base(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    for cand in base_candidates() {
        // 建得出来才算数：不可写的目录当没这个候选
        if std::fs::create_dir_all(&cand).is_ok() {
            return cand;
        }
    }
    std::env::temp_dir()
}

/// 基准目录候选，按优先级排列。
fn base_candidates() -> Vec<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            match cargo_project_root(dir) {
                // cargo 产物：上两级是工程根（搬家后依然对）
                Some(root) => cands.push(root),
                // 便携部署：日志跟 exe 走
                None => cands.push(dir.to_path_buf()),
            }
        }
    }
    // 编译期目录：工程没搬家时它就等于运行期工程根；搬家后可能已不存在
    cands.push(PathBuf::from(MANIFEST_DIR));
    // 兜底：用户目录下的固定位置
    cands.push(user_base());
    cands
}

/// `…\target\release\` → `…\`（工程根目录）；不是 cargo 产物则返回 None。
fn cargo_project_root(dir: &Path) -> Option<PathBuf> {
    let target = dir.parent()?;
    if !target.file_name().is_some_and(|n| n == "target") {
        return None;
    }
    target.parent().map(|p| p.to_path_buf())
}

/// 用户目录下的固定落点（与 WebView2 缓存同源）。
fn user_base() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("dsh-startup-splash")
}

/// WebView2 的缓存目录：固定放到用户 AppData，而不是 exe 旁边。
///
/// 默认行为是 `<exe 名>.WebView2` 建在 exe 同级目录，实测约 10 MB
/// （GrShaderCache / BrowserMetrics / GPUCache 等）。放桌面、放只读目录
/// 都会出问题，所以这里显式指定到 %LOCALAPPDATA%。
fn webview_data_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    let dir = base.join("dsh-startup-splash").join("WebView2");
    let _ = std::fs::create_dir_all(&dir);
    dir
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
    let ui = assets::resolve(args.ui.clone(), &base);
    progress::log_line(
        &log_path,
        &format!(
            "ui source: {}",
            match &ui {
                assets::Source::External(p) => format!("external {}", p.display()),
                assets::Source::Embedded => "embedded".to_string(),
            }
        ),
    );
    let shared = Arc::new(Shared {
        json: std::sync::Mutex::new(String::from("{}")),
        finished: std::sync::atomic::AtomicBool::new(false),
    });

    let observer = resolve_observer(&base, args.observer.clone());
    progress::log_line(&log_path, &format!("base dir: {}", base.display()));

    let dsh_exe = if args.demo {
        PathBuf::new()
    } else {
        args.exe
            .or_else(default_dsh_exe)
            .ok_or_else(|| "找不到 DeepSeek Harness.exe，请用 --exe 指定路径".to_string())?
    };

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

    let shared_web = shared.clone();
    let log_web = log_path.clone();
    let mut web_context = wry::WebContext::new(Some(webview_data_dir()));
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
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

fn serve(
    ui: &assets::Source,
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

    // 内嵌：直接从 exe 里取；外部：读磁盘
    if let Some((bytes, mime)) = ui.read(name) {
        return Response::builder()
            .header(CONTENT_TYPE, mime)
            .header("cache-control", "no-store")
            .body(Cow::Owned(bytes.to_vec()))
            .unwrap();
    }
    if let Some(dir) = ui.dir() {
        if let Ok(bytes) = std::fs::read(dir.join(name)) {
            return Response::builder()
                .header(CONTENT_TYPE, assets::mime_for(name))
                .header("cache-control", "no-store")
                .body(Cow::Owned(bytes))
                .unwrap();
        }
    }
    Response::builder()
        .status(404)
        .body(Cow::Owned(Vec::new()))
        .unwrap()
}