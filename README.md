# 千面 DSH · Qianmian DSH

> One DSH, a thousand faces.

面向 Windows 的 DeepSeek Harness（DSH）多实例启动器，使用 Tauri 2、Rust 和 Vue 3 构建。千面不修改、不重打包也不内置 DSH：官方程序按版本保存在千面的数据目录中，可被多个实例共用；每个实例只保存自己的配置、插件、会话、Electron 数据和工作区，互不干扰。

![千面 DSH 主界面](docs/screenshots/dashboard.png)

## 功能

- **下载管理**：从官方 GitHub Releases 读取版本并标记已下载的版本；从 DeepSeek 官方 CDN 下载最新版 Windows x64 安装包，支持暂停、继续、重试和删除，下载完成后由官方安装器静默安装到千面数据目录，可直接打开下载文件夹。
- **创建实例**：默认先选千面下载管理中已安装的官方版本，也可改用「选择程序」，选择本机官方 `DeepSeek Harness.exe` 或官方安装包。名称可留空；可选择继承本机官方 DSH 的插件与配置，或使用干净的默认配置。
- **实例管理**：首页提供启动／停止、详情、打开文件夹、编辑、复制和备份；重命名与删除在「编辑」内，删除会移入 Windows 回收站，运行中的实例不可改名或删除。
- **备份与恢复**：支持完整、配置、插件、工作区四类备份，可导入／导出 ZIP、恢复到原实例或恢复为全新实例（工作区备份仅能恢复原实例）。恢复前校验备份包，恢复原实例前自动保存安全备份。
- **设置**：可迁移数据目录、设置附加启动参数和停止等待时间。关闭启动器不会停止运行中的实例。

## 获取与运行

从 [GitHub Releases](https://github.com/changyicy/qianmian-dsh/releases) 下载 Windows x64 便携包，解压后运行 `QianmianDsh.exe`。支持 Windows 10 / 11 x64，无需另装 Node.js、Rust 或 Visual Studio；缺少 WebView2 Runtime 的系统请先安装微软 Evergreen Runtime。

千面不内置 DSH，也不提供模型或账号。默认数据和下载目录位于 `%LOCALAPPDATA%\QianmianDsh`，可在设置中迁移；迁移前需停止所有实例。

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
- 版本列表来自官方 GitHub Releases，安装包来自 DeepSeek 官网。官网目前只提供最新版 Windows x64 安装包，历史版本仅显示版本号及是否已下载。
- 插件与配置继承自本机官方 DSH；插件由各作者提供，首次使用可能需要联网、登录或额外授权。
- 备份可能包含登录会话、插件数据和私人文件，分享前请脱敏。

## 反馈

问题、建议或兼容性反馈请提交到 [GitHub Issues](https://github.com/changyicy/qianmian-dsh/issues)。

## 许可

[GNU General Public License v3.0 only](LICENSE)
