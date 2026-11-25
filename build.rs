//! 把图标与版本信息写进 exe 的资源段。
//!
//! 只影响 Windows 目标；其它平台直接跳过。
//! 资源段里的版本号与 Cargo.toml 的 version 保持同源，避免两处漂移。

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=build.rs");

    #[cfg(windows)]
    {
        let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/app.ico");
        res.set("ProductName", "DeepSeek Harness 启动器");
        res.set("FileDescription", "启动画面启动器");
        res.set("FileVersion", &version);
        res.set("ProductVersion", &version);
        res.set("OriginalFilename", "dsh-startup-splash.exe");
        res.set("InternalName", "dsh-startup-splash");
        res.set("LegalCopyright", "MIT License");
        // rc.exe 与 Windows SDK 一般能被 winresource 自动发现；
        // 找不到时会明确报错，而不是静默跳过图标。
        if let Err(e) = res.compile() {
            panic!("写入 exe 资源失败（图标 / 版本信息）：{e}");
        }
    }
}