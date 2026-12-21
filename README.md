# 千面 DSH · Qianmian DSH

> One DSH, a thousand faces.

面向 Windows 的 DeepSeek Harness（DSH）多实例管理器，使用 Tauri 2、Rust 和 Vue 3 构建。每个实例拥有独立的程序、配置、插件、数据和工作区，互不影响。

![千面 DSH 主界面](docs/screenshots/dashboard.png)

## 功能

- **实例**：优先使用已校验的官网最新下载版，也可选择本机已有的完整 DSH；名称可留空。支持启动／停止、打开文件夹、详情、编辑、复制、备份；重命名和删除在「编辑」内，运行中的实例不可改名或删除。
- **继承已有插件**：在「选择程序」中选择本机千面实例的 `DeepSeek Harness.exe`，新实例会继承该实例的已安装插件、插件设置、账号环境和记忆数据；会话与工作区保持独立。普通 DSH 程序仍按全新配置安装，源实例不会被修改。
- **下载**：在创建页下载 DSH 官网最新的 Windows x64 版，查看进度和速度，暂停、继续或移除未完成任务。安装包默认保存在千面内部下载目录，可直接打开。
- **备份**：支持完整、配置、插件、工作区四类备份，可新建、删除、导入／导出 ZIP，并恢复到原实例或新实例；恢复前校验，写回前自动创建安全备份。
- **设置**：可迁移数据目录，设置实例的附加启动参数和停止等待时间。关闭启动器不会停止运行中的实例。
- **数据安全**：复制会保留程序、配置、会话和插件，副本使用新的空白工作区；删除会将实例移入 Windows 回收站。备份可能包含登录会话和私人文件，分享前请脱敏。

## 获取与运行

从 [GitHub Releases](https://github.com/changyicy/qianmian-dsh/releases) 下载 Windows x64 便携包，解压后运行 `QianmianDsh.exe`。支持 Windows 10 / 11 x64，无需安装 Node.js、Rust 或 Visual Studio；缺少 WebView2 Runtime 的精简系统请先安装微软 Evergreen Runtime。

千面不内置 DSH，也不提供模型或账号。首次创建需从官网下载最新版，或选择本机已有的完整 DSH；账号、模型和插件服务由 DSH 或对应插件提供。下载、校验和解包均在千面目录内完成，不运行官方安装向导，不影响已有 DSH。

默认数据位于 `%LOCALAPPDATA%\QianmianDsh`，包含实例、备份、下载和日志。可在设置中迁移数据目录，迁移前需停止所有实例。

## 从源码运行

需要 Windows x64、Node.js 20+、Rust stable、MSVC C++ 生成工具和 WebView2。

```powershell
git clone https://github.com/changyicy/qianmian-dsh.git
cd qianmian-dsh
npm install
npm run tauri dev    # 开发运行
npm run tauri build  # 生产构建
cargo test --manifest-path src-tauri/Cargo.toml --lib  # 后端测试
```

## 说明

- 仅支持 Windows x64；可执行文件未做商业代码签名，Windows SmartScreen 可能提示未知发布者。
- 官网下载与解包依赖上游版本的可用性、包结构和网络；失败时会明确报错，不会视为成功。旧插件、恢复的数据及外部服务可能需要重新登录或配置。
- 继承的插件由各自作者提供，首次启动时可能按自身逻辑启动本地服务或连接外部服务；传入的登录凭据、插件数据只保存在本机新实例内。需要完全独立的账号或服务身份时，请在实例内重新登录或配置。

## 反馈

问题、建议或兼容性反馈请提交到 [GitHub Issues](https://github.com/changyicy/qianmian-dsh/issues)。

## 许可

[GNU General Public License v3.0 only](LICENSE)
