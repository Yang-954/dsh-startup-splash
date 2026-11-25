//! 界面资源的两种来源：exe 旁边的 `ui/`（可换素材）或编译期内嵌（单文件可跑）。
//!
//! 查找顺序：
//!   1. `--ui` 显式指定
//!   2. exe 所在目录的 `ui/`（或 `--base` 下的 `ui/`）
//!   3. 编译期内嵌资源（`include_bytes!`）
//!
//! 前两条任意一条命中，就完全用外部文件；否则整体回退到内嵌，
//! 不做「部分文件外部、部分内嵌」的混搭，避免换素材时出现新旧混杂。

use std::path::{Path, PathBuf};

/// 内嵌资源表：路径 → 字节。体积主要来自视频，约 4.7 MB。
static EMBEDDED: &[(&str, &[u8])] = &[
    ("index.html", include_bytes!("../ui/index.html")),
    ("video.mp4", include_bytes!("../ui/video.mp4")),
    ("poster.jpg", include_bytes!("../ui/poster.jpg")),
    ("logo.svg", include_bytes!("../ui/logo.svg")),
];

pub enum Source {
    /// 外部目录：读磁盘，用户可替换素材
    External(PathBuf),
    /// 内嵌：从 exe 自身取
    Embedded,
}

impl Source {
    /// 读取一个资源。`name` 是相对路径（如 `index.html`、`video.mp4`）。
    /// 返回 (字节, MIME)。
    pub fn read(&self, name: &str) -> Option<(&'static [u8], &'static str)> {
        match self {
            Source::Embedded => EMBEDDED
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, bytes)| (*bytes, mime_for(name))),
            Source::External(_) => None, // 外部走磁盘，由调用方处理
        }
    }

    pub fn is_embedded(&self) -> bool {
        matches!(self, Source::Embedded)
    }

    pub fn dir(&self) -> Option<&Path> {
        match self {
            Source::External(p) => Some(p.as_path()),
            Source::Embedded => None,
        }
    }
}

/// 解析界面来源。`explicit` 来自 `--ui`，`base` 是日志基准目录。
pub fn resolve(explicit: Option<PathBuf>, base: &Path) -> Source {
    if let Some(p) = explicit {
        if p.join("index.html").exists() {
            return Source::External(p);
        }
    }
    let beside = base.join("ui");
    if beside.join("index.html").exists() {
        return Source::External(beside);
    }
    // exe 旁边也试一次：base 可能是编译期项目目录（cargo run 场景）
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let ui = dir.join("ui");
            if ui.join("index.html").exists() {
                return Source::External(ui);
            }
        }
    }
    Source::Embedded
}

pub fn mime_for(name: &str) -> &'static str {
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