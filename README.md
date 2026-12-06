# LLM Router

Rust + `eframe = 0.27` / egui 桌面大模型路由器。服务只监听 `127.0.0.1`，提供 OpenAI-compatible Chat Completions API，可将请求转换后转发到 OpenAI-compatible、Anthropic Messages 或 Google Gemini 上游。

## 启动

```bash
cargo run --release
```

在「供应商与模型」可从内置列表选择常用服务商，或添加自定义上游。内置项会预填 Base URL 和协议；仍需按服务商控制台填写模型 ID、API Key，并先点「测试连接」。默认 API 监听 `127.0.0.1:8080`。

内置模板共 20 个：OpenAI、Anthropic、Google Gemini（原生及 OpenAI-compatible）、DeepSeek、OpenRouter、NVIDIA NIM、MiniMax、ModelScope、智谱 BigModel Coding、Kimi Coding、AIHubMix、Agnes AI Hub、阿里云百炼、SiliconFlow、Groq、Mistral AI、xAI Grok、Together AI、Fireworks AI。第三方 Base URL 和协议可能随服务商更新，请以服务商文档为准。

## 总览面板

总览可按「今日 / 24 小时 / 7 天 / 30 天 / 全部」筛选，显示客户端请求、输入 Token、缓存 Token、输出 Token 和估算费用。路由拓扑展示启用供应商的活跃度、健康度、Token 流向与平均耗时；最近请求按一次客户端调用聚合，展示回退链路中每个供应商/模型的耗时与状态；模型用量表按供应商/模型汇总尝试、成功、Token、缓存、平均耗时和最近使用时间。范围统计基于内存保留的最近 5000 次上游尝试，「全部」的顶部卡片使用持久化累计值。

## AI 对话

侧栏「AI 对话」内置聊天页，会话保存在应用配置目录的 `chats.json`（含图片附件，会随时间增长）。支持：

- 通过本地路由流式输出并逐段渲染，可随时停止；
- Markdown 渲染（标题、列表、表格、代码块、链接）与图片渲染；
- 图文问答：选择或拖入本地图片，自动压缩为 JPEG 并以 `image_url` data URL 发送；模型选择为 `auto` 时优先使用标记「视觉」的模型；
- 会话管理：新建、切换、重命名、删除，每个会话可独立选择模型；
- 用户附件和 Markdown 图片（本地/HTTP）直接显示。

聊天页依赖本地路由服务；若未启动，可在页面内启动。图片压缩后仍受设置页「最大请求体字节」限制。

## 本地 API

- `GET /health`：本地服务健康状态
- `GET /v1/models`：上游模型和别名
- `POST /v1/chat/completions`：OpenAI-compatible 请求

`model: "auto"` 按供应商/模型顺序尝试。公开模型别名可以映射到有序回退目标，目标写作 `Provider/model` 或 `model`。

```bash
curl http://127.0.0.1:8080/v1/chat/completions \
  -H 'Authorization: Bearer YOUR_LOCAL_KEY' \
  -H 'Content-Type: application/json' \
  -d '{"model":"auto","messages":[{"role":"user","content":"你好"}]}'
```

设置本地 API Key 后，`/v1/models` 和 `/v1/chat/completions` 要求 `Authorization: Bearer ...`；留空则关闭此鉴权。`/health` 不要求认证。

## 上游协议

- **OpenAI-compatible**：保留 Chat Completions 请求/响应结构，可自定义路径、认证 Header、额外 Header 和代理。
- **Anthropic Messages**：将常见 system/user/assistant 消息、工具声明与 tool-use 响应转换为 OpenAI-compatible 结构；支持文本 SSE 事件转换。
- **Google Gemini**：转换常见文本消息、system 指令、generation 参数及 function declarations/calls；支持 `generateContent` 和文本 SSE `streamGenerateContent`。

供应商 Base URL 应按其 API 文档填写。Anthropic 默认路径为 `/v1/messages`；Gemini 会按模型名拼接 `models/{model}:generateContent` 或流式端点。上游测试使用协议对应的 models 列表接口。

**协议适配边界：**当前适配聚焦文本聊天、常见工具调用与图片输入（OpenAI `image_url` data URL/HTTP 在 Anthropic/Gemini 间转换）；音频/视频、部分内联文件、所有供应商专属参数及工具调用的流式参数片段仍未完整转换。各供应商对模型列表、计费字段和 SSE 细节的差异也可能需要单独验证。

## 模型池与发现

在供应商编辑器中点击「获取模型列表」可读取上游 `/models`（Anthropic、Gemini 使用各自端点），并尝试识别模型 ID、上下文长度、能力标签和价格。若上游公开了 `:free` 标记或零价格，可一键把识别出的免费模型加入模型池；也能逐个添加。

若供应商 `/models` 没有提供上下文、价格或能力，可在模型池点击「AI 补全缺失信息」。应用会选择已启用且近期健康的模型，让大模型按 JSON 补全缺失字段；供应商已提供的字段不会被覆盖。AI 推断的模型会带 `AI` 标记，仅供参考；补全会调用一次或多次上游模型并产生少量 Token 消耗。

总览中的模型池显示近 30 次尝试的健康度、平均延迟、上下文、能力、价格、额度和综合分。供应商可设置「首选 / 经济 / 免费兜底」层级；标记为免费的模型自动进入免费兜底层，回退顺序为首选→经济→免费。层内可手动排序，或选择综合均衡、最快优先、可靠优先、最低成本、能力优先策略。可为供应商设置月 Token 额度，剩余值按本地自然月成功请求记录估算；这不是供应商账户的实时余额查询。模型目录没有公开的价格、上下文或额度时显示「未知」；只有显式点击 AI 补全才会让大模型推断缺失字段，并标记 `AI`。成功响应含 `x-routed-via`、`x-routing-strategy` 和 `x-upstream-latency-ms`，用于观察实际路由结果。设置页还可启用无损 JSON 工具结果精简：只对 `role=tool`/`function` 且能被解析的 JSON 移除格式空白，不改 JSON 值；其他文本保持原样。

## 路由、限额与统计

支持 429、5xx、401/403、408 和连接故障的重试/切换；其他上游错误在还有候选时也会继续尝试下一个模型，全部失败时返回最后一个上游错误（上游 401/403 对客户端表现为 502）。`auto` 模式下每次上游尝试最多等待 20 秒（不超过超时设置），近期失败的模型会排到候选末尾，避免某个挂起的模型拖住整个请求。连续上游故障会冷却 30 秒，避免每次请求都撞上故障供应商。可配置每上游重试次数、超时、请求体大小、并发数、每分钟请求数、模型白名单和转发 Header 白名单。

路由尝试追加写入 JSONL，应用启动时恢复统计；时间线可导出 CSV。Token 用量来自上游 usage；费用按配置的每百万输入/输出 Token 价格估算，不等同供应商账单。流式调用会在完成时尝试读取 usage；客户端中断时可能无法记录尾部用量。上游 HTTP Client 会按供应商复用连接池，SSE 按到达的完整行即时转发，并关闭常见代理的响应缓冲；首 Token 与生成速度仍主要取决于上游模型和网络。

## 密钥和桌面集成

- 上游 Key 和本地网关 Key 存入系统凭据库（Windows Credential Manager、macOS Keychain、Linux Secret Service）；导出的 JSON 配置不包含密钥。若凭据库不可用，界面会提示密钥只在当前运行期有效。
- Unix 配置文件权限设为当前用户读写；仍建议保护配置和日志。不要把敏感令牌放进自定义 Header JSON，因为它会随脱敏配置一同导出。
- 支持系统托盘菜单：显示/隐藏窗口、启动/停止服务、退出。托盘事件在后台监听；主窗口隐藏时仍可通过「显示窗口」唤醒。关闭窗口可选择隐藏到托盘。
- 支持 Linux XDG Autostart、macOS LaunchAgent 和 Windows 当前用户 Run 项登录自启动；登录启动时以 `--start-minimized` 运行并启动路由服务。平台策略或桌面环境可能阻止托盘/自启动，设置保存时会报告自启动错误。

配置文件保存在系统应用配置目录（Windows `%APPDATA%\LLMRouter`、macOS `~/Library/Application Support/LLMRouter`、Linux `$XDG_CONFIG_HOME/llmrouter` 或 `~/.config/llmrouter`），并从当前目录或程序目录的旧版 `llmrouter.json` 自动迁移。默认 JSONL 日志路径仍相对于启动工作目录。配置可在设置页导入/导出；导出路径和日志路径可自行修改。Linux 桌面编译系统托盘依赖时，可能需要安装发行版提供的 AppIndicator/GTK 开发包；凭据库使用 Secret Service，需要 libdbus 开发包（如 Debian/Ubuntu 的 `libdbus-1-dev`）以及可用的 GNOME Keyring/KWallet。
