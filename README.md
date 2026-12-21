# 千面 DSH · Qianmian DSH

> **One DSH, a thousand faces.** 为 DeepSeek Harness 打造的多实例管理桌面端。

千面 DSH 是一个面向 Windows 的 DeepSeek Harness 启动器：在一台电脑上创建多个相互隔离的 DSH 实例，分别管理运行环境、插件、会话、记忆与工作区，也能备份、迁移和恢复它们。

![千面 DSH 主界面](docs/screenshots/dashboard.png)

## 功能

- **多实例管理**：在一个面板查看全部实例及其运行状态，支持新建、启动、停止、切换窗口、编辑、复制和删除。实例独立运行，打开或关闭启动器不会停止其他实例。
- **真正的实例隔离**：每个实例拥有自己的运行时、`DSH_HOME`、Electron 用户数据、配置、插件与会话目录。启动时使用实例专属的 profile，并把新实例的工作区登记写入自己的配置，不与其他实例或默认 DSH 共用。
- **灵活创建**：可以从本机已有的完整 DSH 安装复制运行时，也可以把已下载并校验的版本安装为独立实例。复制实例会复制程序、配置、会话和插件，并为副本准备全新的空白工作区。
- **备份与迁移**：支持完整备份、配置备份、插件备份和工作区备份。备份可导出为 ZIP、重新导入，并恢复为新实例；支持带内嵌运行时的兼容恢复包，恢复时会重定位旧路径并校验归档。
- **版本下载**：从可配置的 HTTPS 更新源读取版本清单，下载安装包后校验 SHA-512，再交给官方安装程序处理。
- **可维护性**：查看运行日志、打开实例或配置目录、调整停止等待时间与启动参数，并将整个数据目录迁移到其他磁盘。

## 技术栈

- **桌面框架**：[Tauri 2](https://tauri.app/)
- **后端**：Rust（实例生命周期、归档与恢复、下载、配置与隔离）
- **前端**：Vue 3 + Vite
- **目标平台**：Windows 10 / 11 x64

## 开发与构建

### 环境要求

- Windows 10 / 11 x64
- [Node.js](https://nodejs.org/) 20 或更高版本，以及 npm
- [Rust](https://www.rust-lang.org/tools/install) stable、MSVC 工具链
- Visual Studio 的「使用 C++ 的桌面开发」生成工具
- Microsoft Edge WebView2 Runtime（Windows 11 通常已预装）

### 本地运行

```powershell
git clone https://github.com/changyicy/qianmian-dsh.git
cd qianmian-dsh
npm install
npm run tauri dev
```

### 生产构建

```powershell
npm run tauri build
```

**前端**构建产物在 `dist/`，**Rust 可执行文件**在 `src-tauri/target/release/`，打包后的安装程序位于 Tauri 生成的 bundle 目录中。

### 测试

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --lib
```

备份测试会在系统临时目录中创建隔离夹具，不会触碰真实实例。核心恢复路径覆盖：自包含快照不依赖源实例且不改写原工作区、普通完整备份恢复到私有工作区、仅工作区备份的限制等。

## 项目结构

```text
.
├─ src/                       # Vue 3 界面与交互
│  ├─ App.vue                 # 页面、表单与调用 Tauri Commands
│  ├─ style.css               # 主题与布局
│  └─ assets/                 # 应用内图标与 Logo
├─ src-tauri/
│  ├─ src/
│  │  ├─ lib.rs               # 命令注册与应用入口
│  │  ├─ instance.rs          # 创建、启动、停止、复制、删除、迁移
│  │  ├─ backup.rs            # 备份、导入、恢复与归档清理
│  │  ├─ download.rs          # 版本清单、下载与校验
│  │  ├─ state.rs             # 配置、存储位置与并发操作锁
│  │  ├─ models.rs            # 前后端共享数据结构
│  │  └─ util.rs              # 路径、校验、原子写入等工具
│  ├─ capabilities/           # Tauri 权限声明
│  ├─ icons/                  # 桌面与安装包图标
│  ├─ Cargo.toml
│  └─ tauri.conf.json
├─ docs/screenshots/          # README 截图
├─ index.html
├─ package.json
└─ vite.config.js
```

## 数据放在哪里

启动器默认把自身数据放在 `%LOCALAPPDATA%\QianmianDsh`，其中的 `versions\` 为每个实例保存一份独立目录，另有备份和可恢复的回收目录。删除实例时目录先移入启动器的 `trash`，不会影响默认 DSH 数据或其他实例。存储位置可在「设置」中迁移。

备份包可能包含登录会话、私人配置、记忆和本地工作区文件。分享、提 issue 或上传日志前请先检查并清除敏感信息，不要把私人实例备份提交到仓库。

## 已知限制

- 当前为 Windows 专用实现，会调用 Windows 进程与资源管理器接口。
- 千面提供实例隔离、环境和生命周期管理；具体模型、插件、远端服务及兼容性取决于所安装的 DeepSeek Harness 版本与对应插件。升级前建议先备份。
- 兼容恢复包中的旧插件可能需要重新登录、补充外部程序或重新授权远端服务。

## 许可

本项目以 [GNU General Public License v3.0 only](LICENSE) 发布。
