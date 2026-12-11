# 开发与打包

## macOS

安装 Xcode Command Line Tools（`xcode-select --install`）和 Rust stable，首次构建需要下载 Cargo 依赖。

```sh
cargo run --locked -p gimage-app
cargo test --locked --workspace
./scripts/package-macos.sh
```

打包输出为 `dist/GImage-<版本>-macos-<架构>.zip`。构建架构须与所用 Rust 工具链一致；Homebrew 源提供 Apple 芯片版。公开分发若要满足默认 Gatekeeper 验证，需要 Developer ID 签名及 Apple 公证。系统媒体格式的读取能力取决于 macOS 与系统解码器。

## Windows（x64）

安装 Rust stable、GNU 目标（`rustup toolchain install stable-x86_64-pc-windows-gnu`）和 MinGW-w64。构建需要 `gcc.exe`、`dlltool.exe`、`ar.exe`、`windres.exe`。把工具加入 PATH，或用 `GIMAGE_MINGW_BIN` 指定其目录。

```powershell
. ./scripts/setup-toolchain.ps1
cargo +stable-x86_64-pc-windows-gnu build -p gimage-app
cargo +stable-x86_64-pc-windows-gnu test --workspace
./target/debug/gimage.exe
./scripts/package.ps1
```

`scripts/package.ps1` 从 `Cargo.toml` 读取版本，并生成 `dist/GImage-<版本>-win64.zip`。安装 Visual Studio 2022 C++ Build Tools 和 MSVC Rust 工具链后，可给运行、打包脚本传 `-Skia`。可用 `CARGO_TARGET_DIR` 改变构建位置。

Windows 和 macOS 的应用内更新都使用发布页上的 ZIP。Windows 包保留脚本生成的 `GImage-<版本>-win64/gimage.exe` 路径：更新器验证 ZIP 的 SHA-256，只提取该可执行文件，并在替换前再次校验。手动安装和 Scoop 使用同一个 Windows ZIP。

**Windows 迁移：** 只支持 EXE 的旧版本不能自动安装 ZIP-only 发布。第一次发布包含新更新器的版本时，可额外保留一份同版本 EXE 作为一次性过渡，或者请旧版用户从发布页下载 ZIP 手动覆盖一次；之后的版本只需上传 Windows ZIP；跳过过渡版、仍在 EXE-only 版本上的用户需要手动更新一次。不要删除历史发布中的 EXE。

在 Windows 上可运行 `powershell.exe -NoProfile -File scripts/test-update-zip.ps1` 验证更新包校验、提取和下载重试。


## 数据和缓存

- Windows：设置、目录数据库和恢复记录放在 `%APPDATA%\GImage\`；缩略图与日志在 `%LOCALAPPDATA%\GImage\`。
- macOS：设置、目录数据库和恢复记录放在 `~/Library/Application Support/GImage/`；缩略图与日志在 `~/Library/Caches/GImage/`。
- 编辑草稿只在当前会话内存中保留。确认保存前不会覆盖原文件。应用内更新会校验下载哈希；通过包管理器安装的副本，建议继续用原包管理器更新。

更多工程约定见 [ADR](adr/) 和 [测试计划](test-plan.md)。
