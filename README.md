# dsh-startup-splash

给 DeepSeek Harness 加一块**启动画面**：启动那十几秒显示真实进度，主窗口出现后自动关闭。

当前版本是 **Rust 实现（0.2.0）**：原生窗口 + WebView2，无控制台、无边框、启动失败可见。
早期 PowerShell 版已退役，机制说明保留在 [docs/DESIGN.md](docs/DESIGN.md)。

## 它做了什么

```
点击 exe
   │
   ├─ 0.2s  进程起来（无控制台）
   ├─ 0.5s  无边框窗口出现（800×480，居中）
   ├─ 1.0s  WebView2 载入启动画面，开始显示进度
   │
   ├─ 启动 DSH（CREATE_NO_WINDOW，不弹控制台）
   ├─ 读 observer.jsonl        → 已激活 N / M
   ├─ 读进程树（进程数 / 内存）  → 加载引擎段（按进程数推进，内存只展示）
   ├─ 读 dsh-stdout.txt `dsh web:` → 就绪
   └─ 检测可见主窗口            → 100%，0.5s 后关闭
```

进度四段：**启动引擎 0→37% · 加载插件 37→54% · 加载服务 54→91% · 呈现界面 91→100%**。

## 快速开始

前提：**DSH 已完全退出**（托盘右键 → 退出）。

```powershell
cargo build --release
.\target\release\dsh-startup-splash.exe
```

只想验证画面、不动 DSH：

```powershell
.\target\release\dsh-startup-splash.exe --demo
```

## 构建

前置：Rust 1.100+ · VS Build Tools（MSVC 14.52 + Windows SDK 26100）· WebView2 Runtime。

```powershell
cargo build --release     # 产物 target\release\dsh-startup-splash.exe，约 5.4 MB（含内嵌素材）
```

## 部署：单文件或带素材，都行

**单文件**——只拷 exe，界面来自编译期内嵌资源，拷到哪都能跑：

```
D:\Tools\dsh-splash\dsh-startup-splash.exe
```

**带素材**——exe 旁边放 `ui/`，则优先用外部文件，换素材不必重新编译：

```
D:\Tools\dsh-splash\
├── dsh-startup-splash.exe
└── ui\
    ├── index.html
    ├── video.mp4      ← 换这个即可换背景
    ├── poster.jpg
    └── logo.svg
```

查找顺序：`--ui` → exe 旁边 `ui/` → `--base` 下 `ui/` → **内嵌**。命中外部就完全用外部，不做新旧混搭。

## 缓存与日志落在哪

| 内容 | 位置 | 说明 |
|---|---|---|
| WebView2 缓存 | `%LOCALAPPDATA%\dsh-startup-splash\WebView2\` | **不在 exe 旁边**，约 9 MB，可随时删 |
| `launcher.log` | 基准目录 `base\`（见「路径解析」） | 10 轮轮转 |
| `dsh-stdout.txt` / `dsh-stderr.txt` | 基准目录 `base\` | 每次启动截断重写 |
| `observer.jsonl` | 项目目录 `runtime\` | 由观察者插件决定，与 exe 位置无关 |

> 0.1.x 曾把缓存建在 exe 同级的 `<exe 名>.WebView2` 目录（约 10 MB）。放桌面时会多一个碍眼的文件夹，0.2.0 起固定到 AppData。旧目录可以手动删。

## 参数

| 参数 | 作用 |
|---|---|
| `--demo` | 演示模式：假进度、不启动 DSH，10 秒自动关闭 |
| `--exe <path>` | 指定 DeepSeek Harness.exe（默认 `%LOCALAPPDATA%\Programs\DeepSeek Harness\`，或环境变量 `DSH_EXE`） |
| `--observer <path>` | 指定观察者 jsonl（默认 `runtime\observer.jsonl`） |
| `--ui <dir>` | 指定界面目录（默认优先 exe 旁边 `ui\`，没有则用内嵌资源） |
| `--base <dir>` | 指定基准目录（日志、stdout/stderr 的位置） |

**已有实例时不会重复启动**：检测到 DSH 在跑，直接调用 `dsh://open` 把旧窗口唤到前台，连窗口都不建（实测 575 ms）。

## 路径解析

```
base = --base
     > 运行期工程根目录（exe 在 target\<profile>\ 下时，取上两级）
     > exe 所在目录（便携部署，拷到哪日志跟到哪）
     > 编译期项目目录（仅当它还在）
     > %LOCALAPPDATA%\dsh-startup-splash（兜底）
```

日志跟着 exe 走，拷到任意位置都行。每轮日志开头会写 `base dir:` 与 `ui source:`（`embedded` 或 `external <路径>`），不用猜。

**为什么不能只认编译期目录**：旧版本把「exe 在 `target\` 下」一律当成 cargo 产物，回退到编译期 `CARGO_MANIFEST_DIR`。
工程一旦改名或搬家，那条路径就失效了，而日志必须写在 `base\dsh-stdout.txt`——目录不存在，
`File::create` 直接报 `os error 3`，启动器弹「无法创建 …dsh-stdout.txt：系统找不到指定的路径」。
现在的规则按**运行期**实际路径推导，并保证 `base` 目录能建出来：**不会再因为日志目录不存在就让启动失败**。

> 遇到上面那个报错，而 `base dir:` 又指向一个已经不存在的目录，说明 exe 是工程搬家前编译的：
> 在工程当前目录重新 `cargo build --release` 即可（编译期路径会随之刷新）。

## 日志

| 文件 | 位置 | 轮转 |
|---|---|---|
| `launcher.log` | `base\launcher.log` | **保留最近 10 轮**（按 `boot start` 切分） |
| `dsh-stdout.txt` | `base\dsh-stdout.txt` | 每次启动截断重写 |
| `dsh-stderr.txt` | `base\dsh-stderr.txt` | 每次启动截断重写 |
| `observer.jsonl` | `runtime\observer.jsonl` | **保留最近 10 轮**（按 `mount` 切分） |

每轮关闭时写一行汇总：

```
summary total=18.09s engine=6.25 plugins=3.00 services=6.80 present=2.04 peak_mem=1208MB procs=17
```

## 目录

```
src/main.rs      窗口、无边框、自定义协议 dshsplash://、静态资源服务、路径解析
src/assets.rs    界面资源：内嵌表 + 外部优先的解析
src/progress.rs  启动 DSH、读 jsonl、算四段、写 state.json（内存态）、日志轮转
src/win32.rs     进程快照/进程树/内存/可见窗口/对话框/协议唤起
observer/        观察者插件（只读订阅 Cordis 事件，写 runtime\observer.jsonl）
runtime/         运行期产物（jsonl），可随时删
ui/index.html    启动画面；换素材只改 ui/video.mp4
scripts/         observer 的安装/卸载/回滚脚本（install.ps1 / uninstall.ps1）
docs/            DESIGN.md（PowerShell 版设计与踩坑记录，已标注退役）
```

## 进度是怎么来的（不靠猜）

| 信号 | 来源 | 用于 |
|---|---|---|
| 进程树进程数 | 进程快照（父子边带创建时间校验） | 阶段①带宽 |
| 已激活插件数 | 观察者插件写的 `observer.jsonl` | 阶段②带宽 |
| 服务进程数 | 进程树里非 Electron 子进程 | 阶段③带宽 |
| 进程树内存 | `K32GetProcessMemoryInfo` | **只展示，不驱动进度** |
| `dsh web:` | 宿主 **stdout 重定向到 `dsh-stdout.txt`**，轮询该文件 | 判定就绪 |
| 可见主窗口 | `EnumWindows` + `IsWindowVisible` | 判定呈现、收尾 |

> **为什么不显示 CPU 时间（0.1.3 起移除）**：CPU 秒是“工作量”，墙钟是“时间”，两个不同口径。启动期大量时间在等 I/O，CPU 数字平着不动，展示出来只会让人误判成“卡住”；反过来多核并行时 CPU 秒又会大于实际秒数。所以只保留**内存占用**（它是真实占用，不涉及口径换算），阶段①改用进程数推进——**进程出现才前进，否则停在原地**。

> **为什么 stdout 固定写文件、绝不用管道**：启动器在主窗口出现后就退出了。若它握着 DSH stdout 的管道读端，读端一关，DSH 下一次写 stdout 就是 `EPIPE: broken pipe`，Electron 主进程会弹 "A JavaScript error occurred in the main process"。0.1.0 踩过这个坑。

> **进度只许前进**：阶段②的分母（总 fiber 数）会边加载边涨，阶段③的服务进程会退出，原始值都可能回退，所以最终 pct 取历史最大值。

## 观察者插件

`observer/` 是一个极小的 Cordis 插件，以 junction 挂在 profile 下：

```
%USERPROFILE%\.dsh\profiles\desktop\node_modules\dsh-startup-hook → <项目>\observer
```

它只订阅 `internal/plugin` / `internal/status`，每条「fiber 激活」同步追加一行到 `runtime\observer.jsonl`，异常全吞，绝不影响 DSH 启动。

**启动结束后 30 秒自动静默**：启动器在主窗口出现时写 `runtime\launch-complete.json`，插件看到该标记满 30 秒即退订并关闭文件，之后运行期不再产生同步写开销；不经过启动器启动（没有标记）时用挂载后 3 分钟兜底。静默时会写一行 `{"type":"silenced"}`。

重装 / 卸载：

```powershell
pwsh -NoProfile -File scripts\install.ps1
pwsh -NoProfile -File scripts\uninstall.ps1
```

## 已知限制

- **必须 DSH 完全退出**才能真正启动一次（单实例机制），在跑的实例只会被唤起
- 首帧约 1.0 s：WebView2 冷启动无法避免；窗口本身 0.5 s 就出来了
- 阶段带宽（37/54/91）沿用 PowerShell 版实测值，换机器/插件数量会略有偏差
- 没有做透明与圆角（素材本身不需要）
- 便携部署时记得连 `ui/` 一起拷

## 回滚

删掉 `target/`、`runtime/`、日志即可恢复“干净”状态；卸载观察者插件用 `scripts\uninstall.ps1`。
PowerShell 版已移除，如需历史实现见 `docs/DESIGN.md` 与 git 历史。