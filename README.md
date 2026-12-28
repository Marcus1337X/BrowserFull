<p align="center"><img src="cli/ui/art/browserlite.png" width="64" height="64" alt="BrowserLite 指纹 B 图标"></p>

# BrowserLite

在 Windows 上让 AI 通过 MCP 操作浏览器。你可以在桌面管理独立环境、查看网页画面和操作日志，也可以让 Agent 分析网络请求、读取响应正文、导出 HAR。

**[下载 BrowserLite.exe](https://github.com/Marcus1337X/BrowserLite/releases/latest/download/BrowserLite.exe)** · [所有版本](https://github.com/Marcus1337X/BrowserLite/releases) · [SHA-256 校验文件](https://github.com/Marcus1337X/BrowserLite/releases/latest/download/BrowserLite.exe.sha256) · [MCP 工具清单](MCP-Tools.md)

适用于 **Windows x64**。EXE 内置 Chromix、桌面面板和 MCP 服务。无需另装浏览器内核、Rust、Node.js 或 Python。

## 第一次使用

1. **放好文件。** 把 `BrowserLite.exe` 放进可写目录，例如 `C:\工具\BrowserLite\`。双击启动，首次运行会在旁边的 `data\kernels` 解压内核。
2. **创建环境。** 点击「环境 → 添加环境」，等待「正在生成指纹」结束。记下列表中的六位编号。首次启动列表为空。
3. **连接客户端。** 打开「设置 → 连接」，选择 Codex、Claude Code 或 Antigravity，点击「一键配置」，重启对应客户端。看到「已连接」后即可操作。
4. **试一次。** 把下面的示例编号换成自己的，发给已连接的 Agent。

> 用 BrowserLite 在环境 123456 中打开 https://example.com/，告诉我页面标题和第一个链接的文字。页面先留着，我要查看画面。

在「环境」中选中该环境，再点「画面」。浏览器在后台运行，画面只供查看。用完后，右键环境选择「停止环境」，或让 Agent 关闭它。

## 日常操作

| 想做什么 | 在哪里操作 |
| --- | --- |
| 切换环境 | 最多保存 10 个环境，同时只运行 1 个。先停止当前环境，再运行另一个。 |
| 配置代理 | 右键环境 → 配置代理。支持 HTTP、HTTPS 和 SOCKS5，省略协议默认 SOCKS5。保存前检测出口 IP，失败会保留原配置。 |
| 随机化指纹 | 右键环境 → 编辑环境，点击种子旁的刷新按钮并保存。登录数据保留，运行中的环境需重启生效。 |
| 查看网页 | 「画面」按需采集，通常每 3～4 秒更新，静止时约 8 秒。切离「画面」或最小化面板会停止采集。点击画面不会操作网页。 |
| 排查操作失败 | 在「日志」查看选中环境最近 200 条操作。底栏显示连接状态、CPU、内存和磁盘占用。 |

不同环境使用独立的浏览器用户目录。复制环境不会复制登录状态。界面选中项与 MCP 默认环境各自独立，多环境操作建议明确指定编号。

### BrowserFull 的 URL 映射

打开「设置 → 配置」，输入目标域名或完整 URL，点击「分配端口」，再点击「复制入口」。即使还没有创建环境也能分配端口。勾选「启用 URL 映射」后，所有已有环境和新建环境都可以在浏览器工具的 `url` 参数中使用同一入口。开关和分配结果自动保存，从下一次工具调用起生效。

首次安装默认关闭。升级时，只要有一个旧环境已启用映射，全局开关就会开启。配置页优先显示已启用环境的入口，同等条件下优先默认环境，再按编号从小到大选择。多个环境为同一来源分配过不同端口时，原端口在原环境中仍可使用。

虚拟入口只在工具调用中有效。它可能代表远程网站，不提供本地监听服务，也不授予目标访问权限。域名白名单应填写真实目标。启用后，`127.0.0.1` 的 52000～60999 端口段用于虚拟入口，未知端口会报错。

HTTP(S) 入口使用 `http://127.0.0.1:<端口>`，WS(S) 入口使用 `ws://127.0.0.1:<端口>`。相同来源复用端口。域名、协议或有效端口变化时会分配新入口。纯域名和 Cookie Domain 使用以 `.invalid` 结尾的别名。删除环境不会删除手动分配的全局入口。运行中自动发现的其他来源仍按环境保存，环境副本继承已有映射，之后独立维护。

工具层在调用前还原地址，在返回时处理结果副本。工具日志、网络时间线、事件导出、结构化正文和 HAR 使用同一张映射表。浏览器仍按真实协议与域名处理 TLS、登录和 Cookie。具体字段和验证方式见 [URL 映射说明](MCP-Tools.md#url-映射)。

**分享前检查数据。** 域名映射不会清除 Cookie 值、令牌、路径和查询参数。截图、二进制及非结构化网络正文原样保留。原始正文、浏览器资料和映射表仍在本机，请勿分享 `data` 目录。关闭开关不会清除已有映射或重写旧文件。

### 分析网络请求

让 Agent 在开始操作前开启录制，结束后停止录制。可以这样说。

> 用 BrowserLite 在环境 123456 中开始网络录制，打开我指定的测试页并刷新一次。列出失败的请求、状态码和耗时，然后停止录制。不要输出 Cookie、令牌或请求正文。

在需要核对正文时，让 Agent 检查 `complete`、字节数和 SHA-256。未完成的记录可能缺少数据。录制文件会持续占用磁盘，导出需要的记录后再清理。详见[工具和参数](MCP-Tools.md)。

### 其他 MCP 客户端

支持 stdio 的客户端可以参考 [mcp.json](mcp.json)。把 `command` 改成你的实际绝对路径。

```json
{
  "mcpServers": {
    "BrowserLite": {
      "command": "C:\\工具\\BrowserLite\\BrowserLite.exe",
      "args": ["--mcp"]
    }
  }
}
```

<details>
<summary>手动配置 Codex</summary>

在 Codex 的 `config.toml` 中配置以下条目。已使用一键配置时无需重复添加。

```toml
[mcp_servers.BrowserLite]
command = 'C:\工具\BrowserLite\BrowserLite.exe'
args = ["--mcp"]
```

</details>

## 数据、隐私与更新

- **数据位置**　环境、登录状态、配置、日志和已录制的网络数据都在 EXE 旁的 `data` 目录。配置和日志可能含有明文凭据。不要分享或提交该目录，只连接可信客户端。
- **出口检测**　不设代理时使用当前网络。创建和启动环境时通过 [ipwho.is](https://ipwho.is/) 检测出口，服务会看到出口 IP。语言和时区自动匹配，不修改 Windows 设置。轮换代理可能使不同网站看到不同出口。
- **升级或迁移**　先停止环境并退出面板和 MCP 客户端。升级只替换 EXE，保留 `data`。迁移时一起复制两者，移动后重新配置客户端路径。
- **校验下载**　在 EXE 所在目录运行 `Get-FileHash .\BrowserLite.exe -Algorithm SHA256`，与同一版本的校验文件比对。

[许可证](LICENSE) · [第三方声明](NOTICE.md) · **[交给 Agent 继续开发](docs/AGENT-HANDOFF.md)**
