# BrowserLite 开发交接

给接手此仓库的编程 Agent。使用者请看 [README](../README.md)。本页提供代码和验证入口，执行规则以 [AGENTS.md](../AGENTS.md) 为准。

## 接手任务

1. 先读 [AGENTS.md](../AGENTS.md) 和 [开发计划](../BrowserLite-MCP-Plan.txt)。计划包含早期设计。当前成品已内置 Chromix，画面只读且不可放大，部分 MCP 工具已合并。先对照用户最新要求、实际源码和 [MCP 清单](../MCP-Tools.md)。
2. 查看 `git status -sb`、`git log -3 --oneline` 和与任务相关的差异，保留用户未提交的文件。记录分支、提交和当前 EXE 哈希。不要把本机的 `dist/data`、浏览器配置、真实代理、Cookie、HAR 或凭据提交到仓库。
3. 确认本轮要改变的行为和需要保留的行为。按小阶段汇报改动、云端运行链接、检查结果和替换状态。不要在本机运行任何可能触发编译的命令，包括 `cargo check` 和单测。

## 从哪里改

| 任务 | 首先查看 | 需要一起核对 |
| --- | --- | --- |
| 启动和进程生命周期 | [main.rs](../cli/src/main.rs)、[runtime.rs](../cli/src/lite/runtime.rs) | 双击启动 GUI，`--mcp` 使用 stdio。关闭客户端和关闭 GUI 的行为取决于谁启动了浏览器。 |
| 环境、数据库、并发 | [lite.rs](../cli/src/lite.rs)、[provision.rs](../cli/src/lite/provision.rs) | GUI 与 MCP 共用 SQLite。最多 10 个环境，最多同时运行 1 个，采集指纹也占用运行名额。每个编号使用独立用户目录。 |
| 浏览器操作与 MCP | [mcp.rs](../cli/src/mcp.rs)、[工具合并](../cli/src/mcp/lite_groups.rs)、[actions.rs](../cli/src/native/actions.rs) | 检查工具声明、参数转换、执行、返回值与兼容别名。管理工具使用数字 `id`，浏览器工具使用六位字符串 `session`。stdout 仅承载协议。 |
| 代理、地区和指纹 | [proxy.rs](../cli/src/lite/proxy.rs)、[locale.rs](../cli/src/lite/locale.rs)、[observe.js](../cli/src/lite/observe.js) | 保持出口检测、保存失败回滚、语言和时区自动匹配。仅展示可采集的字段。验证无代理、切换代理和恢复直连。 |
| 请求与响应正文 | [capture.rs](../cli/src/lite/capture.rs)、[events.rs](../cli/src/lite/events.rs)、[CDP 客户端](../cli/src/native/cdp/client.rs) | 区分请求列表、时间线、正文与 HAR。核对录制开关、跳转、编码、分段、字节数、摘要及中断后的 `complete`。禁止将不完整正文标记为成功。 |
| 桌面和只读画面 | [monitor.slint](../cli/ui/monitor.slint)、[monitor.rs](../cli/src/lite/monitor.rs)、[采集端](../cli/src/native/stream/preview.rs)、[显示端](../cli/src/lite/monitor/preview.rs) | 确认切换环境不串帧、离开画面或最小化停止采集、点击不转发。客户端配置见 [client_setup.rs](../cli/src/lite/monitor/client_setup.rs)。 |
| 内核、渲染与安装 | [bundle.rs](../cli/src/lite/bundle.rs)、[package.ps1](../scripts/package.ps1)、[browser.rs](../cli/src/native/browser.rs) | 内核版本、下载地址、大小、SHA-256 和 [声明](../NOTICE.md) 同步更新。保留硬件优先、软件回退和真实 WebGL 像素验证。 |
| 应用图标 | [build.rs](../cli/build.rs)、[资源文件](../cli/ui/browserlite.rc)、[图标目录](../cli/ui/art/) | `browserlite.ico` 给 EXE，`browserlite.png` 给窗口，`browserlite.svg` 为应用图标源稿，`logo.svg` 是面板内标识。验证资源管理器与任务栏两处。 |

## 选择验证范围

本地只做轻量检查，例如 `git diff --check`、配置解析、文档链接和已有成品的短时冒烟。真实桌面、客户端路径等本机特有问题按项目规则串行验证。不要停止用户已有的进程或删除用户环境。

代码变动需要新 EXE 时，推送后手动运行 [Windows x64](https://github.com/Marcus1337X/BrowserLite/actions/workflows/windows.yml)。确认运行的 `head_sha` 等于目标提交。主流程默认快速构建，只有打包后的 EXE 才包含内核。后续工作流的 `build` 填这次 Windows x64 的运行 ID，不能填提交号或某个 job ID。

| 改动 | GitHub Actions 选择 |
| --- | --- |
| 文档 | 核对相对路径、示例和下载链接。无需重新编译。 |
| GUI、画面、图标 | [桌面交互](../.github/workflows/gui.yml)。需要同机性能对比时才填旧版 `baseline`。 |
| MCP 接口或共享分发 | [MCP 检查](../.github/workflows/mcp-desktop.yml) 的 `all_tools=true`，核对实际覆盖数和缺失项。 |
| 网络记录、HAR、正文 | 同一工作流单独运行 `network_only=true`，核对字节和错误标志。按需追加 `extended_network`。 |
| 生命周期或长时资源 | 按需使用 [功能验收](../.github/workflows/acceptance.yml) 或 [持续运行](../.github/workflows/sustained.yml)。前者默认含大文件和 20 轮循环，先核对输入。 |

完整工作流的 Clippy 和工作区测试显式启用 `upstream-cli-tests`。该特性构建独立的 `agent-browser-test`，供继承的 CLI 用例验证上游命令和多会话行为。不要将它打包。正式入口由 [BrowserLite 命令限制测试](../cli/tests/browserlite_cli.rs) 和成品 MCP 测试验证。只运行默认特性会遗漏上游 CLI 集成测试。

性能比较要用同一页面、相同操作节奏和采样时间，分开报告启动峰值、稳定期平均 CPU、工作集与私有内存。工作集相加会重复计算共享页。

## 交付和发布

- 构建或检查失败时保留原版，查看失败步骤，修复后重新验证。云端失败不能改成本地编译。记录未覆盖项，区分成品检查与全量回归。
- 成功后核对提交、`BrowserLite-windows-x64.zip.sha256`、构建日志中的 `Embedded BrowserLite.exe SHA-256` 和解压后的 EXE。按项目规则直接替换本机 `dist/BrowserLite.exe` 并复核，保留 `data`，清理临时下载，说明哪些进程需重启。
- 仅在用户明确要求发布时创建版本标签。发布前先在目标提交运行 `full=true`，核对格式、Clippy、回归与打包。推送 `v*` 标签也会触发完整流程。[格式工作流](../.github/workflows/format.yml) 会自动提交并推送 Rust 格式改动，使用前先确认分支和改动范围。
- [GitHub Releases](https://github.com/Marcus1337X/BrowserLite/releases) 与 Actions 产物分开管理。发布用户指定的成品时，标签应指向该成品的源码提交。附件名保持 `BrowserLite.exe` 和 `BrowserLite.exe.sha256`，附带许可证与第三方声明。不要上传本机整个 `dist`。公开后以未登录身份复核 README 下载入口和附件摘要。

## 首次公开版的追溯入口

[`v2026.12.27`](https://github.com/Marcus1337X/BrowserLite/releases/tag/v2026.12.27) 对应源码 `ed07737`。成品来自 [Windows x64 快速构建](https://github.com/Marcus1337X/BrowserLite/actions/runs/52052754729)，另有 [桌面测试](https://github.com/Marcus1337X/BrowserLite/actions/runs/52053199983)。[版本标签检查](https://github.com/Marcus1337X/BrowserLite/actions/runs/52057832917) 曾在 Rust 格式检查处失败。后续提交 `e03f643` 已通过 [Windows 完整流程](https://github.com/Marcus1337X/BrowserLite/actions/runs/52061027536)，涵盖格式、Clippy、工作区回归和打包。两次构建的 EXE 不同，核对时请使用各自的 SHA-256，不要移动历史标签。
