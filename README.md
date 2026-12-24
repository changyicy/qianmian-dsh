# 千面 DSH

千面 DSH 是面向 Windows 的 DeepSeek Harness 多实例启动器。它让同一台电脑上的多个 DSH 实例各自拥有独立的程序、配置、会话、插件、数据与工作区，启动的始终是官方 DeepSeek Harness 原界面。

## 核心功能

- **实例管理**：创建、启动、停止、重命名、复制、删除和修复实例。每个实例固定在数据目录下的独立文件夹中；修复只补回实例目录并重建插件映射，不清理会话、插件内容或工作区。
- **官方 DSH 获取**：创建官方版本实例时，在向导内选择版本，确认后才下载。当前最新版由 [DeepSeek 官网](https://www.deepseek.com/harness/) 的更新源确认并提供 SHA-512 校验值；历史版本通过归档索引定位到官方 CDN 上的安装包，并核对文件大小与摘要。校验通过后用内置解包工具展开到该实例自己的目录，不运行官方安装程序，也不改动已有 DSH。没有单独的下载管理页。
- **本机程序导入与隐私**：可从本机官方 DSH 或已有千面实例创建新实例。插件继承与登录凭据、记忆数据均为显式选项；凭据和记忆默认不复制。各实例的会话、插件、工作区与记忆数据彼此隔离。
- **后台任务**：下载、安装、复制、删除、修复、备份恢复等耗时操作在右下角显示进度，不弹出全屏遮罩，也不锁住其他实例的操作。
- **备份与恢复**：支持完整、配置、插件、工作区四类备份，可导出、导入 ZIP，并恢复到原实例或恢复为新的独立实例。恢复为新实例时会复制该实例独占的运行时，不与源实例共用程序。
- **设置与迁移**：可调整启动参数与停止等待时间，也可将实例、安装包缓存、备份和日志整体迁移到新的数据目录。

## 获取运行

从 [GitHub Releases](https://github.com/changyicy/qianmian-dsh/releases) 获取任一发行版：

- **安装版**：下载 `QianmianDSH_2.0.0_x64_setup.exe`，按向导安装后从开始菜单或桌面启动「千面 DSH」。安装按当前用户进行，默认位置为 `%LOCALAPPDATA%\Programs\QianmianDSH`；卸载不会删除已创建的实例、备份与缓存。
- **便携版**：下载 `QianmianDsh_2.0.0_x64_portable.zip`，解压后直接运行其中的 `QianmianDsh.exe`，无需安装。便携版与安装版共用 `%LOCALAPPDATA%\QianmianDsh` 数据目录，按需二选一即可。

需要 Windows 10 / 11 x64 和 Microsoft Edge WebView2 Runtime（Windows 11 通常已自带），无需另装 Node.js。千面不内置 DSH，也不提供账号或模型额度。创建官方版本实例时需要联网；实例创建后保存自己的程序，后续启动不依赖再次下载。

## 源码构建

需要 Windows x64、Node.js、Rust 工具链、Tauri 2 的 Windows 构建环境，以及 [NSIS](https://nsis.sourceforge.io/) 3.13。

```powershell
git clone https://github.com/changyicy/qianmian-dsh.git
cd qianmian-dsh
npm install
npm run build
cargo build --release --manifest-path src-tauri/Cargo.toml
makensis src-tauri\installer\qianmian.nsi
```

最后一步生成当前用户的 Windows x64 安装程序 `dist-installer\QianmianDSH_2.0.0_x64_setup.exe`，无需管理员权限。便携版由 `LICENSE` 与重命名为 `QianmianDsh.exe` 的同一编译主程序打包为 ZIP，并附 `.sha256` 校验文件。仅构建前端可运行 `npm run build`，仅编译 Rust 后端可在 `src-tauri` 中运行 `cargo build --release`。

## 主要限制

- 仅支持 Windows 10 / 11 x64；当前发行的安装程序与便携版主程序尚未进行代码签名，Windows SmartScreen 可能提示未知发布者。
- 官方下载页主要提供最新版；历史版本依赖社区归档索引定位官方 CDN 上的旧文件。若归档失效或旧文件已从 CDN 移除，对应版本可能无法获取；已有实例不受影响。
- 官网最新版提供 SHA-512，会强制核对；历史归档没有公开的官方校验值，只能核对官方 CDN 地址、文件大小并记录本地 SHA-512 用于一致性核对，不等同于发布者身份验证。
- 若官方更新源、归档索引、CDN 地址、文件名或安装包结构发生变化，可能需要更新千面才能继续获取。
- 千面负责实例隔离、官方程序获取与启动管理，不修改 DeepSeek Harness 本体；DSH 自身功能、账号与模型配额以官方为准。

## 许可

本项目采用 GPL-3.0-only 许可，详见 [LICENSE](LICENSE)。问题与建议请提交到 [GitHub Issues](https://github.com/changyicy/qianmian-dsh/issues)。
