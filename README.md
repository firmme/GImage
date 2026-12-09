# GImage · 原生轻量图片管理器

Windows x64 便携版可从 [GitHub Releases](https://github.com/firmme/GImage/releases/latest) 下载。解压 ZIP 后运行 `gimage.exe`。在「设置 → 关于」可检查更新。确认后，GImage 会下载对应版本的可执行文件，验证 SHA-256，然后替换并重启。

发布包在本地构建。每个正式版本上传 ZIP 和同版本的 `GImage-<version>-win64.exe`，后者供应用内更新使用。

GImage 是基于 **Rust + Slint** 的本地桌面图片工具，支持浏览、预览、标注和批量转换。编辑以草稿开始，确认保存时才覆盖原图。

当前版本已具备浏览、预览、非破坏性编辑、导出与批处理的代码和 UI 接线，正在进行稳定性完善。下面区分已存在的实现和仍待验收的能力。

## 当前功能

| 功能 | 实现状态 |
| --- | --- |
| 原生桌面窗口 | 无边框 Slint 窗口、描边与 Windows 系统阴影、独立设置和待收录窗口 |
| 目录浏览 | 后台递归扫描、目录变更监听、SQLite 索引、分页、排序、搜索、格式及收藏筛选 |
| 资源库 | 树状浏览、键盘导航、拖拽整理、目录颜色、同级排序和置顶快捷入口 |
| 监控目录 | 自动发现已有和新增图片、视频，在待收录列表中预览并批量移动到资源库 |
| 缩略图 | 后台生成、内存 LRU + 磁盘缓存、网格按行请求 |
| 预览与编辑 | 图片和视频预览、空格切换、底部缩略图、原生全屏、可输入的缩放百分比、EXIF、旋转 / 翻转 / 裁剪 / 调色、标注、草稿、撤销重做 |
| 右键与剪贴板 | 文件、预览、最近文件夹、输入框和图片信息支持右键操作。可复制文件、图片、文件名及普通 Windows 路径 |
| 图像后端 | 纯 Rust image 后端，JPEG / PNG / WebP / GIF / BMP / TIFF / ICO；实际读写能力由运行时探测决定，动画仅首帧 |
| 导出 | 格式转换、尺寸限制、冲突策略、原子写入、原图覆盖保护 |
| 批处理 | 导出、重命名、有界工作池、进度、取消、失败重试、重启后显示中断任务 |
| 设置 | 主题、扫描选项、并发数、缓存配置及清理 |
| 目录同步安全 | 不完整扫描保留未发现的索引；过期扫描不能更新当前目录计数 |
| 子素材层级 | 目录统计与封面覆盖全部层级，显示层级只过滤浏览页的子素材 |

运行 `cargo test --workspace --offline` 可复核自动化测试。原生交互、格式兼容性和大目录性能见 [测试计划](docs/test-plan.md)。

浏览页支持本地资源库、图片和视频预览、收藏、批量回收站操作。标签、GPU 编辑画布和动图播放尚未提供。应用默认离线。

## 本轮更新

- 浏览页新增目录信息面板：直属子目录与文件数量、文件总大小，以及按数量排序的文件类型分布。
- 工具栏新增素材显示大小滑杆，支持 9 档卡片尺寸，网格列数随卡片宽度自适应。
- 打开目录时扫描全部层级，文件夹卡片的封面和子素材数量按全库统计，不再受显示层级影响；「子素材显示层级」只决定浏览页显示到第几层。
- 最近文件夹只记录主动打开的目录，后台扫描与恢复不会污染列表；最近文件夹排序按打开时间。
- 文件、文件夹和选择框的右键菜单可直接打开；预览信息栏收藏按钮可点击切换。
- 修复仅含子目录时不展示子素材、以及切换目录后子素材状态残留的问题。

## 上一轮修复

- 扫描取消、达到数量上限或发生 IO 错误时，仅更新已发现的文件，不把其余索引误标为丢失；完整扫描仍能识别真实删除。
- 状态栏显示数量上限和读取失败；扫描末次进度回调发出的取消也会被保留。
- 快速切换目录时，旧扫描的计数及分页事件不能改写新会话状态。
- 开发和打包脚本自动配置当前进程的 MinGW PATH；支持 `GIMAGE_MINGW_BIN` 自定义位置。

## 技术栈与关键决策

| 主题 | 结论 | 记录 |
| --- | --- | --- |
| UI | Slint + Rust，原生窗口，无 WebView | [ADR 0001](docs/adr/0001-workspace-and-layering.md) |
| 图像后端 | v1 用纯 Rust `image` crate；libvips 保留为计划中的可替换后端 | [ADR 0002](docs/adr/0002-image-engine.md) |
| 工具链 | `stable-x86_64-pc-windows-gnu`（本机无 MSVC 链接器） | [ADR 0003](docs/adr/0003-toolchain-windows-gnu.md) |
| 缩略图缓存 | 路径哈希 + 文件大小 + mtime + 尺寸档 + 版本；临时文件 + 原子替换 | [ADR 0004](docs/adr/0004-thumbnail-cache.md) |
| 批处理安全 | 有界队列、协作式取消、原子导出、默认自动重命名且不改原图 | [ADR 0005](docs/adr/0005-batch-safety.md) |

规格书见 [docs/spec.md](docs/spec.md)（由 `scripts/extract_spec.py` 从 `Image_Toolbox_开发规格书_v1.0.docx` 自动转换，8 个表格完整保留）。

## 快速开始

### macOS

安装 Xcode Command Line Tools（`xcode-select --install`）和通过 rustup 管理的 Rust stable。首次构建需要下载 Cargo 依赖。在仓库根目录运行：

```sh
cargo run --locked -p gimage-app
cargo test --locked --workspace
./scripts/package-macos.sh
```

打包脚本生成 `dist/GImage-<版本>-macos-<架构>.zip`。在 Apple Silicon 上使用 arm64 Rust，在 Intel Mac 上使用 x86_64 Rust，可得到对应架构的 `GImage.app`。解压后双击应用即可启动本地构建。发布到其他 Mac 前需要使用 Developer ID 签名并公证。

macOS 版通过 AVFoundation 预览系统支持的视频，通过 ImageIO 读取系统支持的 HEIC、AVIF 和相机 RAW。带 PDF 预览的 AI 文件可通过 Core Graphics 渲染。视频和相机 RAW 的兼容性取决于系统支持的编码和机型。

文件可在 GImage 与访达之间拖放。在 GImage 用 `⌘X` 剪切、`⌘V` 粘贴可移动文件，`⌘⌫` 可将选中项目移到废纸篓。文件操作遇到同名目标会保护已有文件。访达「服务」菜单提供 GImage 浏览、转换图片和批量重命名入口，服务的显示由系统设置管理。

应用支持系统取色、打印、设置主显示器壁纸、查看文件属性和选择打开方式。macOS 12 及以上可在打包后的应用中设置文件关联。应用内更新要求 GitHub Release 上传对应架构的 ZIP，更新程序会核对 SHA-256 和应用包签名。当前应用包所在目录需要可写。

### Windows 前置条件

- Windows 10/11 x64。
- Rust stable。运行 `rustup toolchain install stable-x86_64-pc-windows-gnu` 安装 Windows GNU 工具链。
- MinGW-w64（需要 `gcc.exe`、`dlltool.exe`、`ar.exe` 和用于嵌入 Windows 图标的 `windres.exe`）。将 MinGW-w64 加入 PATH，或设置 `GIMAGE_MINGW_BIN`。
- 首次构建需要能获取 crates.io 依赖；之后可离线构建（依赖已在本地 Cargo 缓存时）。

### 构建、测试、运行

```powershell
# 配置当前 PowerShell 的 GNU 工具路径（不修改系统环境变量）
. ./scripts/setup-toolchain.ps1

# 构建应用（二进制名 gimage）
cargo +stable-x86_64-pc-windows-gnu build -p gimage-app

# 运行整个 workspace 的单元测试
cargo +stable-x86_64-pc-windows-gnu test --workspace

# 运行调试版二进制
./target/debug/gimage.exe
```

在图库右击图片可复制、预览、编辑、导出或打开文件位置。预览页底栏显示序号、文件大小和像素尺寸。缩放框支持下拉选项、滚轮以 5 个百分点为步长调节和键入百分比。按 `F11` 进入全屏，移动鼠标唤出工具栏，按 `Esc` 退出。点击左侧圆形感叹号显示或关闭 EXIF。

标注工具支持自定义颜色和粗细，直线与箭头可用实线、虚线、点线和波浪线。矩形、椭圆、三角形、五边形和六边形支持拖拽绘制，按住 `Shift` 可约束为正形。自由多边形单击加点，按回车或右击闭合。文字先输入再点击放置，橡皮按整条标注擦除。

编辑和撤销记录保留在本次运行的内存草稿中，离开编辑页后可继续。在编辑页点击「保存」或按 `Ctrl+S`，确认后原子替换图片。重新编码可能移除元数据。也可使用「导出副本」保存草稿，动画和多页图片通过此方式输出当前帧。

Cargo 默认写入仓库中已忽略的 `target/`。可在本地设置 `CARGO_TARGET_DIR` 指定其他目录。

### 开发脚本

```powershell
# 构建并启动调试版（-Release 切换 release）
pwsh -ExecutionPolicy Bypass -File scripts/run-dev.ps1

# release 构建 + 打包为 dist/GImage-<version>-win64.zip（默认离线）
pwsh -ExecutionPolicy Bypass -File scripts/package.ps1
```

使用 Visual Studio 2022 或更新版本的 C++ Build Tools 和 Windows MSVC Rust 工具链时，可加 `-Skia` 构建并启动 Windows 高 DPI 版。发布脚本同样支持 `-Skia`。

`scripts/package.ps1` 会从 `Cargo.toml` 的 `[workspace.package].version` 读取版本号，构建失败或找不到 `gimage.exe` 时直接报错退出。

## 数据与缓存位置

以下路径由 `crates/core/src/paths.rs` 定义，应用启动时初始化相关目录。macOS 的设置、索引及任务恢复记录保存在 `~/Library/Application Support/GImage/`，缩略图及日志保存在 `~/Library/Caches/GImage/`。

| 内容 | 路径 |
| --- | --- |
| 设置 | `%APPDATA%\GImage\settings.json` |
| 目录索引数据库 | `%APPDATA%\GImage\catalog.sqlite3` |
| 批处理恢复记录 | `%APPDATA%\GImage\task-recovery\` |
| 缩略图磁盘缓存 | `%LOCALAPPDATA%\GImage\thumbs\`（`.gthm` 文件） |
| 日志 | `%LOCALAPPDATA%\GImage\logs\` |

- 删除 `settings.json` 会恢复默认设置；损坏的设置文件不会阻塞启动，而是回退默认值并给出警告。
- 删除 `thumbs\` 可强制重建缩略图；缓存写入失败只会记录日志，不影响浏览。
- 数据库存放路径、尺寸、修改时间和旧版本的编辑会话。新的编辑草稿只存在本次运行的内存中。

## 项目结构

```text
GImage/
├─ app/                    # 可执行程序、Slint 构建脚本、依赖注入与命令接线
├─ ui/                     # *.slint：主窗口、主题令牌与各页面
├─ crates/
│  ├─ core/                # 领域类型、ImageEngine trait、编辑参数、设置、路径
│  ├─ engine/              # 纯 Rust 编解码后端（libvips 适配器预留）
│  ├─ catalog/             # 文件夹扫描 + SQLite 索引
│  ├─ cache/               # 内存 LRU + 磁盘缩略图缓存
│  └─ task_queue/          # 有界批处理池 + 协作式取消
├─ docs/
│  ├─ spec.md              # 规格书 Markdown 版（自动转换）
│  ├─ test-plan.md         # 可勾选的测试矩阵
│  └─ adr/                 # 架构决策记录 0001–0005
├─ scripts/
│  ├─ extract_spec.py      # 从 .docx 重新生成 docs/spec.md
│  ├─ run-dev.ps1          # 构建并启动
│  ├─ package.ps1          # Windows release 构建 + 打包
│  └─ package-macos.sh     # macOS release 构建 + 打包
├─ Cargo.toml              # workspace 与 profile
├─ rust-toolchain.toml     # 宿主平台的 Rust stable
└─ .cargo/config.toml      # Cargo 网络配置
```

## 开发约定

1. **不引入 WebView / Electron / CEF。** UI 使用 Slint 原生窗口；默认不联网。
2. **UI 线程只做轻量状态更新。** 扫描、解码、缩略图、编码、SQL 大查询全部在后台；回调 UI 只传小型事件、路径或已解码的图像句柄。
3. **UI 不解码图片。** 所有像素操作经 `gimage_core::ImageEngine`；UI 只消费 `RgbaImage` / Slint 图像句柄。新增后端时不要改业务层类型。
4. **写文件必须原子。** 先写同目录临时文件，`flush` / `sync_all` 后 `rename`；崩溃不能留下可见的半成品。
5. **草稿与保存。** 编辑期间原图只读。可以导出副本，或显式确认后覆盖原文件。
6. **有界并发 + 协作式取消。** 批量任务通过有界队列运行；取消只停止领取新任务，正在编码的项完成并清理临时文件，不强制杀线程。
7. **能力运行时探测。** 不硬编码“支持全部格式”；`CodecCapabilities` 决定 UI 展示哪些导出选项。
8. **路径用 `PathBuf` / `OsString`。** 不要在全局提前转 `String` 后再做 IO；用户可见错误用中文。
9. **测试与证据。** 新功能至少配一个成功用例和一个失败/取消用例；不得把未执行的测试写成已通过。
10. **构建目录不提交。** `target/` 和打包产物 `dist/` 均已忽略。

## 文档

- [产品规格书（Markdown）](docs/spec.md)
- [测试计划与验收矩阵](docs/test-plan.md)
- ADR：
  - [0001 工作区与分层](docs/adr/0001-workspace-and-layering.md)
  - [0002 图像引擎：纯 Rust 后端与 libvips 迁移路径](docs/adr/0002-image-engine.md)
  - [0003 Windows GNU 工具链](docs/adr/0003-toolchain-windows-gnu.md)
  - [0004 缩略图缓存](docs/adr/0004-thumbnail-cache.md)
  - [0005 批处理与文件安全](docs/adr/0005-batch-safety.md)

## 许可证

GImage 源码使用 [MIT 许可证](LICENSE)。应用的「设置 → 关于」包含 Slint 署名。Windows 包附带 [第三方组件与许可证](THIRD_PARTY_LICENSES.md)。
