# GImage

GImage 是一个本地图片工具：浏览素材库、给图片标注、批量转换格式和重命名，少来回切几个软件。

预览会自动播放 GIF、动态 WebP 和 APNG。超出预览限制的动图只尝试显示静态画面；缩略图、编辑和导出仍按单帧处理。

![GImage 素材库：用演示图展示目录与缩略图](docs/screenshots/library-demo.png)

## 安装

**macOS（Apple 芯片）**，已安装 [Homebrew](https://brew.sh/)：

```bash
brew install --cask firmme/tap/gimage
```

先从「应用程序」打开 GImage。如果 macOS 提示无法验证开发者，且确认是从本项目发布页或上述 Homebrew 源安装的版本，前往「系统设置 → 隐私与安全性」，在「安全性」里点「仍要打开」，按系统提示确认。只授权这款应用，不需要关闭系统保护。若系统提示应用会损坏电脑，不要继续打开。[Apple 官方说明](https://support.apple.com/zh-cn/102445)

**Windows（x64）**

首次安装 Scoop：从开始菜单打开普通 **PowerShell**（无需管理员），依次执行：

```powershell
Set-ExecutionPolicy -ExecutionPolicy RemoteSigned -Scope CurrentUser
irm https://get.scoop.sh | iex
scoop install git
```

已安装 Scoop 和 Git 可跳过；找不到 `scoop` 命令时，安装后关闭并重新打开终端。若电脑的组织策略限制脚本执行，请联系管理员。

安装 GImage：

```powershell
scoop bucket add firmme https://github.com/firmme/scoop-bucket
scoop install firmme/gimage
```

已添加 `firmme` 源时，先运行 `scoop update` 即可，不用重复添加。安装后在开始菜单搜索 **GImage**。也可到 [GitHub Releases](https://github.com/firmme/GImage/releases/latest) 下载对应平台的 ZIP；包管理器中的版本可能与发布页不同。

## 怎么用

- **找图：** 打开素材目录，按缩略图浏览、搜索或加收藏；也能预览系统支持的视频。
- **看图与标注：** 点开图片，缩放查看细节，或裁剪、旋转、添加文字和箭头。编辑先保留为草稿，需要时另存为副本。
- **批量处理：** 用「格式转换」批量改格式或尺寸，用「批量重命名」先预览新文件名，再执行。

![GImage 图片预览：打开一张演示图](docs/screenshots/preview-demo.png)

截图使用专门制作的演示素材，不含个人照片、文件路径或账号信息。

## 开发与许可

- [构建、打包和数据目录](docs/development.md)
- [产品规格](docs/spec.md) · [测试计划](docs/test-plan.md) · [架构决策](docs/adr/)
- [MIT 许可证](LICENSE) · [第三方许可证](THIRD_PARTY_LICENSES.md)
