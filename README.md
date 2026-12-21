# 千面 DSH · Qianmian DSH

> **One DSH, a thousand faces.** 为 DeepSeek Harness 打造的 Windows 多实例管理桌面端。

千面 DSH 用 Tauri 2、Rust 和 Vue 3 重写：把 DeepSeek Harness 的运行时、配置、插件、数据和工作区收进彼此独立的实例目录，让它们在同一台电脑上互不打扰。

![千面 DSH 主界面](docs/screenshots/dashboard.png)

## 下载使用（普通用户）

到 [Releases](https://github.com/changyicy/qianmian-dsh/releases/latest) 下载 `QianmianDsh_3.0.1_x64_portable.zip`，解压后双击其中的 `QianmianDsh.exe` 即可，不需要安装或运行任何开发工具。当前发布的是单文件免安装便携版（不是 NSIS 安装程序）。升级前建议先在旧版中备份，并退出正在运行的千面 DSH。

## 3.0.1 更新

这次更新集中解决备份与恢复时窗口长时间没有反馈、看起来像卡死的问题：

- **后台执行，不再冻结界面**：备份、恢复到原实例、恢复为新实例、导入和导出都移出界面线程；处理 700 MB 以上的备份时，进度环、计时和其他界面反馈持续响应。
- **每一步都有反馈**：备份、导入、解压、校验、写入与恢复会显示当前阶段、已完成百分比或不确定进度动画及已用时间；导出和取消选择也有明确提示。成功或失败后，加载遮罩会自动收起，按钮恢复可用。
- **备份更稳，失败不再留下半个包**：大文件改为分块复制与流式校验，写入磁盘、校验进度和清理都纳入同一流程；取消、导入失败或恢复失败会清理临时文件，错误原因直接显示在界面上。
- **恢复数据更完整**：恢复为新实例时会复制插件目录并修正实例内的依赖链接；恢复到原实例前先创建安全备份，再写回配置、插件与工作区。原有备份包、实例数据与路径不会被迁移到其他位置。
- **更谨慎地处理导入包**：导入前检查 ZIP 结构、清单格式、加密条目、解压后大小、校验和与路径安全；损坏、缺清单、未知格式或含目录穿越路径的归档会被拒绝。

详细验收范围与已知限制见 [3.0.1 发布说明](docs/RELEASE_NOTES_3.0.1.md)。

## 主要功能

- **一键创建独立实例**：选择本机一份完整的 DSH 安装主程序，千面把整份安装复制到自己的版本目录，再建立该实例专属的配置、Electron 数据、插件和空白工作区。
- **实例隔离**：启动时注入每个实例自己的 `DSH_HOME`、`--user-data-dir` 与工作区登记，清理继承的公共管理环境变量。开关启动器不会停掉正在运行的实例。
- **日常管理**：启动、停止（超时只结束该实例的进程树）、查看详情与运行日志、打开实例目录、改名、删除到可恢复的回收目录，以及复制出带独立空白工作区的副本。
- **备份与恢复**：支持完整、配置、插件、工作区 4 种备份；可以导出为 ZIP、重新导入、恢复到原实例，或把完整／配置／插件备份恢复成全新的独立实例。恢复自带运行时的旧实例包时无需源实例仍然存在。大型备份操作在后台执行，并实时展示阶段、进度与耗时。
- **版本下载与安装**：从可配置的 HTTPS 更新源读取通道清单，下载后校验 SHA-512，再尝试调用官方 NSIS 安装程序把运行时放进启动器的版本目录。**这条下载安装链路尚未用官方线上安装包完成全链路实机验收**，界面会如实报告失败；创建实例目前最稳妥的来源仍是本机已安装的完整 DSH。
- **设置**：管理实例存储位置及迁移、附加启动参数、正常退出等待时间和更新源。

## 普通用户需要装什么？

| 场景 | 需要什么 |
| --- | --- |
| 运行发布包里的千面 DSH | Windows 10 / 11 x64；Microsoft Edge WebView2 Runtime（Windows 11 一般已有；精简版系统若缺少，需要装一次微软的 Evergreen Runtime）。**不需要** Node.js、Rust、Visual Studio、npm 或任何脚手架。 |
| 在千面里创建并启动 DSH 实例 | 还需要一份 DeepSeek Harness 桌面程序作为运行时来源。千面安装包本身**不内嵌** DSH 运行时，因此空白电脑要先有官方 DSH 安装或可用的恢复包。 |
| 从源码开发或自行构建 | 才需要 Node.js 20+、Rust stable、MSVC C++ 生成工具和 WebView2；见下文。 |

千面把运行时复制到实例自己的目录，所以之后启动、停止和备份不要求源 DSH 一直留在原处；但首次创建不会凭空生成 DSH，也不会替你登录账号或下载模型。桌面图标、窗口内图标和安装程序图标使用同一套 3.0 蓝青渐变标识。

## 从源码构建

### 环境

- Windows 10 / 11 x64
- Node.js 20+ 与 npm
- Rust stable 与 MSVC 工具链
- Visual Studio「使用 C++ 的桌面开发」生成工具
- Microsoft Edge WebView2 Runtime

### 命令

```powershell
git clone https://github.com/changyicy/qianmian-dsh.git
cd qianmian-dsh
npm install
npm run tauri dev
```

生产构建：`npm run tauri build`。前端在 `dist/`，可执行文件在 `src-tauri/target/release/`，NSIS 安装程序位于 `src-tauri/target/release/bundle/nsis/`。

后端库测试：`cargo test --manifest-path src-tauri/Cargo.toml --lib`。备份恢复测试在系统临时目录建立隔离夹具，不会触碰真实实例；界面验收使用隔离数据目录单独启动。

## 项目结构

```text
.
├─ src/                       # Vue 3 界面
│  ├─ App.vue                 # 页面、表单与 Tauri Commands
│  ├─ style.css               # 主题与紧凑布局
│  └─ assets/                 # 应用内 3.0 标识
├─ src-tauri/
│  ├─ src/
│  │  ├─ lib.rs               # 命令注册、窗口与入口
│  │  ├─ instance.rs          # 创建、启动、停止、复制、删除、迁移
│  │  ├─ backup.rs            # 备份、导入、恢复与旧实例重定位
│  │  ├─ download.rs          # 版本清单、下载、校验与安装
│  │  ├─ state.rs             # 配置、存储位置与并发锁
│  │  ├─ models.rs            # 共享数据结构
│  │  └─ util.rs              # 路径、校验、原子写入等
│  ├─ capabilities/           # Tauri 权限声明
│  ├─ icons/                  # 桌面与安装包图标
│  ├─ Cargo.toml
│  └─ tauri.conf.json
├─ docs/screenshots/          # README 配图（真实界面）
├─ index.html
├─ package.json
└─ vite.config.js
```

## 数据放在哪里

默认数据目录是 `%LOCALAPPDATA%\QianmianDsh`，配置与数据可分别位于 `%LOCALAPPDATA%\QianmianDsh\LauncherConfig.json` 和设置指定的 `dataRoot`。`versions\` 下每个实例是一份独立目录，另有备份、下载、日志与回收目录。删除实例时整份目录移入启动器的 `trash`，不影响默认 DSH 数据或其他实例；可在设置页迁移数据根目录，迁移前请先停止实例。

备份可能包含登录会话、私人配置、记忆和工作区文件。公开分享前请自行检查敏感信息，不要把私人备份或日志上传到仓库。

## 已知限制

- 当前只支持 Windows x64。本地构建的可执行文件没有商业代码签名，SmartScreen 可能提示未知发布者。
- 千面负责实例隔离和生命周期，不提供模型或账号；插件、远端服务和旧版本的兼容性取决于对应的 DSH 与插件。恢复或升级后旧插件可能需要重新登录、补充外部程序或重新授权。
- 安装包不包含 DeepSeek Harness 运行时。版本下载／静默安装仍属实验路径，失败时不会改动其他实例或默认 DSH。
- 完整备份含工作区，可能很大；运行中的实例不能做完整备份。插件和外部服务的数据不保证全部位于实例目录内。

## 许可

[GNU General Public License v3.0 only](LICENSE)
