# BrowserFull MCP 工具清单

默认公开 98 个工具，禁用截图后为 96 个。除 browserfull、browserfull_debug 外，表中名称省略 agent_browser_ 前缀。指定环境时，browserfull 用数字 id，浏览器操作用六位字符串 session。

## 会话与数据

- 浏览器工具只用 `session` 指定环境。`react_inspect.id` 是组件编号，`confirm.id` 和 `deny.id` 必须匹配当前待处理的确认编号。传错编号后可以用正确编号重试。
- 四个剪贴板工具使用当前环境的会话内文本缓冲区。复制前选中文本，粘贴前聚焦输入框。关闭环境后缓冲区清空，不读写 Windows 剪贴板。
- 下载先落到当前环境的下载目录，指定目标文件后再移动。请在删除环境前保存需要保留的文件。删除环境会清除该环境的日志、流程、抓包记录和会话文件，保留已用编号以避免复用。独立导出的文件由用户管理。
- 启动浏览器时加载 React 调试钩子。在 React 页面加载后调用 `react_tree` 获取组件编号。用同一标签页开始和结束 `react_renders`。
- 网络记录按每次跳转分别显示状态码。HAR 的 `bodySize` 记录传输正文长度，`content.size` 记录解码后的长度。缺少可核验长度的上传保留未验证标志。

## 关键词替换

「设置 → 配置」中的关键词规则适用于所有环境。原词、替换词去除首尾空白后不能为空、相同或与其他规则的任一侧重复，停用的规则也参与校验。匹配和冲突检查均不区分大小写，词内、词首和词尾都能匹配。同一位置优先匹配长词，反向还原使用规则中原词的大小写。替换结果在本轮不再参与匹配。

工具返回时先映射域名，再替换文字。调用时先还原文字，再还原域名。快照、标题、文字定位参数、日志、时间线、HAR 和结构化正文中的普通文字参与转换。JSON 字段名、元素引用、CSS 选择器、URL 路径与参数名、脚本参数、凭据字段、截图及非结构化网络正文不做关键词替换。此功能无法识别所有敏感信息，也不会重写已导出的文件。

使用替换词调用文字等待和查找时忽略大小写。URL 普通查询参数值中的替换词带有 `~编号~`，回传时请保留编号，以恢复原始拼写和编码。

「禁用截图工具」会隐藏并拒绝 agent_browser_screenshot 和 agent_browser_diff_screenshot，禁用网址对比的截图选项，也适用于批量调用和回放。已缓存工具列表的客户端可刷新列表。

## URL 映射

在 BrowserFull 的「设置 → 配置」中开启 URL 映射并分配端口。所有已有和新建环境共用这个开关及手动分配的入口。调用 `agent_browser_open` 时，把复制的入口（例如 `http://127.0.0.1:52781/start`）传给 `url`，用 `session` 指定环境。入口可代表远程站点，不要用本机地址的信任规则授权。持久化环境的打开网页和新建标签工具不支持启动白名单。直接读取网址时，`agent_browser_read` 的 `allowedDomains` 仍按真实目标域名校验。

| 内容 | 工具层行为 |
|---|---|
| URL | 按协议、规范化主机和有效端口分配。路径、查询和片段中的域名及嵌套跳转地址也会映射，其余内容保留。未知虚拟端口、错误协议和其他环境未登记的地址会报错。 |
| 工具结果 | 同时转换 MCP 文本和结构化结果，覆盖错误信息、动态 JSON 键、表单键及值。重用旧日志保存流程时，步骤会按当前环境映射后再保存。 |
| 环境列表 | 全局开关启用时，按各环境的映射表转换配置副本，并从列表中省略代理配置，原配置仍留在本机。 |
| 请求头和响应头 | Host 保留主机与端口形式。Origin 支持 `null`，Referer 保留后缀，Location 区分绝对、协议相对与路径相对形式。 |
| Cookie | 传回同一环境给出的 Domain，保留表示父域的前导点。浏览器处理会话、Secure、HttpOnly 与 SameSite。需要分区键等完整属性时使用 `cookies_set_curl` 的 JSON 数组输入。不支持从不透明分区键恢复 Cookie。 |
| 正文 | JSON、嵌套 JSON 和 URL 编码表单按内容转换。用 `body.next` 分页，按返回副本的 `bytes` 和 `sha256` 校验。未完整采集的文本正文无法安全转换时会报错。 |
| 录制与导出 | 时间线、事件导出和 HAR 使用环境映射。HTTP 状态、时序及实际传输长度保持原值。映射不会重写网页执行的 JavaScript、访问白名单或本地路径。 |

二进制、截图及其他原样返回的内容可能包含可识别信息。独立域名按已知后缀或环境已登记的主机名识别。对于使用私有后缀或单标签主机名的站点，先用完整 URL 分配入口。普通文本中的未登记单词无法可靠区分为主机名。域名映射不隐藏出口 IP、指纹或令牌，也不限制对本机数据库的直接访问。用 GitHub Actions 的 **MCP desktop probes** 选择 `mapping_only` 可在独立的临时环境验证映射链路。

## 9 个合并工具

每次调用必填 action。下表列出每个动作对应的旧名称，顺序一致。旧名可以直接调用，不再单独列入 tools/list。日志与回放继续使用原有名称，已有流程无需转换。

| 工具 | action | 参数与用途 | 兼容旧名 |
|---|---|---|---|
| `navigation` | `back`、`forward`、`reload` | 后退、前进、刷新当前标签页 | `back`、`forward`、`reload` |
| `page_info` | `url`、`title` | 读取当前网址或标题 | `get_url`、`get_title` |
| `element` | `text`、`html`、`value`、`count`、`box`、`styles`、`visible`、`enabled`、`checked` | 必填 selector。读取文本、HTML、值、数量、边界、样式、可见性、可用性或勾选状态。按名称查询属性仍用 get_attr | `get_text`、`get_html`、`get_value`、`get_count`、`get_box`、`get_styles`、`is_visible`、`is_enabled`、`is_checked` |
| `checkbox` | `check`、`uncheck` | 必填 selector。勾选或取消勾选 | `check`、`uncheck` |
| `key_event` | `down`、`up` | 必填 key。按住或松开按键。完整按键和组合键用 press | `keydown`、`keyup` |
| `keyboard_input` | `type`、`insert` | 必填 text。向焦点位置逐键输入或直接插入文本 | `keyboard_type`、`keyboard_insert_text` |
| `mouse_button` | `down`、`up` | 可选 button。按住或松开鼠标键 | `mouse_down`、`mouse_up` |
| `react_renders` | `start`、`stop` | 可选 json。开始或停止 React 渲染记录 | `react_renders_start`、`react_renders_stop` |
| `page_logs` | `console`、`errors` | 读取控制台消息或页面错误。clear=true 会清空所选日志 | `console`、`errors` |

用 `agent_browser_element` 读取输入框的值时，传入 `{"action":"value","selector":"#email","session":"123456"}`。动作缺失或不在枚举中时，调用会被拒绝。

## 89 个独立工具

| 用途 | 数量 | 工具 |
|---|---:|---|
| 环境管理与调试 | 2 | `browserfull`、`browserfull_debug` |
| 页面与会话 | 5 | `open`、`close`、`read`、`pushstate`、`session_info` |
| 标签页、窗口和框架 | 8 | `tab_new`、`tab_list`、`tab_switch`、`tab_keep`、`tab_close`、`window_new`、`frame_switch`、`frame_main` |
| 页面结构与定位 | 4 | `snapshot`、`get_attr`、`find`、`highlight` |
| 鼠标与触摸 | 10 | `click`、`dblclick`、`hover`、`drag`、`mouse_move`、`mouse_wheel`、`scroll`、`scroll_into_view`、`tap`、`swipe` |
| 输入与表单 | 5 | `focus`、`fill`、`type`、`press`、`select` |
| 等待 | 7 | `wait_ms`、`wait_for_selector`、`wait_for_text`、`wait_for_url`、`wait_for_load`、`wait_for_function`、`wait_for_download` |
| 剪贴板 | 4 | `clipboard_read`、`clipboard_write`、`clipboard_copy`、`clipboard_paste` |
| 弹窗与审批 | 5 | `dialog_status`、`dialog_accept`、`dialog_dismiss`、`confirm`、`deny` |
| 文件与页面对比 | 7 | `upload`、`download`、`screenshot`、`pdf`、`diff_snapshot`、`diff_screenshot`、`diff_url` |
| 网络与媒体 | 10 | `network_requests`、`network_request`、`network_route`、`network_unroute`、`network_har_start`、`network_har_stop`、`set_headers`、`set_credentials`、`set_offline`、`set_media` |
| Cookie 与网页存储 | 7 | `cookies_get`、`cookies_set`、`cookies_set_curl`、`cookies_clear`、`storage_get`、`storage_set`、`storage_clear` |
| 脚本与性能诊断 | 7 | `eval`、`trace_start`、`trace_stop`、`profiler_start`、`profiler_stop`、`vitals`、`a11y` |
| React 调试 | 3 | `react_tree`、`react_inspect`、`react_suspense` |
| WebMCP | 4 | `webmcp_list`、`webmcp_invoke`、`webmcp_result`、`webmcp_cancel` |
| 批量执行 | 1 | `batch` |
