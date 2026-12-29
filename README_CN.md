# Jcowork - 云端多人共用 AI Agent

基于 Rust（axum + tokio）和 React 构建的云原生、多人共用 AI Agent，支持严格的用户隔离、持久化记忆、定时提醒及多 LLM 提供者。

[English](./README.md) | 中文

## 架构总览

```
┌─────────────────────────────────────────────────┐
│                   客户端                          │
│  (Web UI / API)                                  │
└──────────────────┬──────────────────────────────┘
                   │ WebSocket / REST
┌──────────────────▼──────────────────────────────┐
│           网关层 (axum + tokio)                    │
│  ┌──────────┐ ┌──────────┐ ┌──────────────────┐ │
│  │ 认证 &   │ │ 会话     │ │  消息分发路由     │ │
│  │ 用户管理 │ │ 管理器   │ │  (多平台适配)     │ │
│  │  (JWT)  │ │(DashMap) │ │                   │ │
│  └──────────┘ └──────────┘ └──────────────────┘ │
└──────────────────┬──────────────────────────────┘
                   │ 每用户独立 mpsc channel
┌──────────────────▼──────────────────────────────┐
│        UserActor（每用户独立 tokio 任务）           │
│  ┌──────────┐ ┌──────────┐ ┌──────────────────┐ │
│  │ Agent    │ │ Prompt   │ │  上下文引擎       │ │
│  │ Loop     │ │ Builder  │ │  (压缩器)         │ │
│  └──────────┘ └──────────┘ └──────────────────┘ │
│  ┌──────────┐ ┌──────────┐ ┌──────────────────┐ │
│  │ 记忆     │ │ 技能     │ │  工具注册表       │ │
│  │ 管理器   │ │ 系统     │ │  & 分发器         │ │
│  └──────────┘ └──────────┘ └──────────────────┘ │
└──────────────────┬──────────────────────────────┘
                   │
┌──────────────────▼──────────────────────────────┐
│             存储与外部服务                          │
│  ┌──────────┐ ┌──────────┐ ┌──────────────────┐ │
│  │  SQLite  │ │  文件    │ │  LLM 提供者       │ │
│  │ (每用户  │ │  存储    │ │ (DeepSeek,Qwen,   │ │
│  │ 独立DB) │ │ (沙箱化) │ │  Moonshot,Ollama)  │ │
│  └──────────┘ └──────────┘ │
└─────────────────────────────────────────────────┘
```

### 多用户并发模型

每个用户拥有一个独立的 **UserActor**（tokio 任务）和专属 mpsc 通道：

- **DashMap<UserId, UserActorHandle>** — 无锁并发会话查找
- **每用户隔离** — 独立的 SQLite 数据库、工作空间、记忆存储、技能库
- **无跨用户共享可变状态** — 零锁竞争
- **异步 I/O** — 某用户的 LLM 流式响应不会阻塞其他用户
- **空闲回收** — UserActor 在超时后自动关闭释放资源

```
WebSocket 连接 → JWT 验证 → DashMap 查找/创建 UserActor → 通过 mpsc 转发消息 → AgentLoop 处理
```

## 项目结构

```
jcowork/
├── Cargo.toml                        # Workspace 根配置
├── crates/
│   ├── jcowork-server/                  # 可执行文件：axum 服务器入口
│   ├── jcowork-gateway/                 # HTTP + WebSocket + 认证 + 会话管理
│   ├── jcowork-agent/                   # AgentLoop、PromptBuilder、ContextEngine
│   ├── jcowork-memory/                  # MemoryProvider、BuiltinSQLite、Manager
│   ├── jcowork-skills/                  # 技能 CRUD、Patch、Loader
│   ├── jcowork-tools/                   # Tool trait、注册表、10+ 工具实现
│   ├── jcowork-llm/                     # LlmProvider trait、JSON 驱动配置、SSE 流式
│   ├── jcowork-storage/                 # 数据库、迁移、文件存储
│   ├── jcowork-cron/                    # 定时任务调度器
│   ├── jcowork-desktop/                 # Tauri v2 桌面应用（Mac/Windows）
│   ├── jcowork-feishu/                  # 飞书/LocalizedMessage机器人集成
│   └── jcowork-logs/                    # JSONL 日志写入器
├── web/                               # React + Vite 前端
├── providers.json                    # LLM 提供者与模型配置
├── Makefile
└── .env.example
```

### Crate 依赖关系

```
jcowork-server
  └── jcowork-gateway
        ├── jcowork-agent
        │     ├── jcowork-llm
        │     ├── jcowork-memory → jcowork-storage
        │     ├── jcowork-skills → jcowork-storage
        │     ├── jcowork-tools → jcowork-memory, jcowork-skills, jcowork-storage
        │     └── jcowork-cron
        ├── jcowork-feishu
        └── jcowork-storage
```

## 核心模块

| 模块 | Crate | 说明 |
|------|-------|------|
| Agent Loop | `jcowork-agent::loop` | 每用户独立 AgentLoop 实例，mpsc 流式输出 |
| Prompt Builder | `jcowork-agent::prompt` | 注入扫描，记忆/技能注入 |
| Memory Manager | `jcowork-memory::manager` | Provider 架构，每用户 SQLite FTS5 + jieba 中文分词 |
| Context Engine | `jcowork-agent::context` | Compressor trait，保护首尾消息模式 |
| Skill System | `jcowork-skills::manager` | 技能 CRUD + patch + frontmatter 解析 |
| Tool Registry | `jcowork-tools::registry` | Rust trait objects，`dyn Tool` 分发 |
| Gateway | `jcowork-gateway` | axum REST + WebSocket，DashMap 会话 |
| Delegate | `jcowork-agent::delegate` | tokio::spawn 子 Agent 任务 |
| Cron Scheduler | `jcowork-cron::scheduler` | 每用户定时任务，基于 `cron` crate |
| Auth | `jcowork-gateway::auth` | JWT + Argon2（多用户认证） |

## 桌面应用（macOS / Windows / Linux）

基于 [Tauri v2](https://tauri.app/) 构建的原生桌面应用，支持 macOS、Windows 和 Linux（Ubuntu），将完整的后端 + 前端打包为单一可安装程序 — 无需 Docker 或 Node.js。网页搜索和文档解析仍需要本机 Python 环境（见[配置 Python 环境](#3-配置-python-环境用于网页搜索和-pdf-解析)）。

**下载安装包：**

| 平台 | 格式 | 下载 |
|------|------|------|
| macOS (Apple Silicon) | `.dmg` | [Jcowork_0.2.11_aarch64.dmg](https://github.com/jcowork/jcowork/releases/download/v0.2.11/Jcowork_0.2.11_aarch64.dmg) |
| Windows (x64) | `.msi` | [Jcowork_0.2.11_x64_en-US.msi](https://github.com/jcowork/jcowork/releases/download/v0.2.11/Jcowork_0.2.11_x64_en-US.msi) |
| Windows (x64) | `.exe` | [Jcowork_0.2.11_x64-setup.exe](https://github.com/jcowork/jcowork/releases/download/v0.2.11/Jcowork_0.2.11_x64-setup.exe) |

**macOS 安装：**
1. 下载并打开 `.dmg` 文件
2. 将 `Jcowork.app` 拖入「应用程序」文件夹
3. 从「应用程序」或 Spotlight 启动 Jcowork
4. 应用会自动启动后端服务并打开对话窗口

> **注意：** 如果 macOS 提示"Jcowork 已损坏，无法打开"，在终端运行以下命令移除隔离标记：
> ```bash
> xattr -cr /Applications/Jcowork.app
> ```
> 这是因为应用尚未经过 Apple 公证。运行命令后即可正常打开。

**Windows 安装：**
1. 下载 `.msi` 或 `.exe` 安装程序
2. 运行安装程序并按提示完成安装
3. 从开始菜单启动 Jcowork

**从源码构建：**

**macOS 一键重建**

准备好 Node.js 24+、npm、Rust 和 Tauri CLI 2 后，在仓库根目录运行 `./scripts/rebuild-mac.sh`。脚本会运行前端测试，构建前端和桌面应用，完成本地签名后退出旧版，安装到 `/Applications/Jcowork.app` 并重启。请先保存输入并等待正在执行的任务完成。

脚本会检查健康接口和前端资源。验证失败时尝试恢复原应用，成功后不保留旧版。仅构建和校验应用包可运行 `./scripts/rebuild-mac.sh --build-only`。

**Ubuntu / Linux 系统依赖**（构建前必须安装）：

```bash
sudo apt-get update && sudo apt-get install -y pkg-config \
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
  librsvg2-dev libxdo-dev
```

- `pkg-config` — `openssl-sys` 需要它来定位 OpenSSL；缺失时构建会提前失败并报 `failed to run custom build command for openssl-sys`
- `libwebkit2gtk-4.1-dev` + `libgtk-3-dev` — Tauri v2 Linux 端 WebView（WebKitGTK）依赖
- `libayatana-appindicator3-dev`、`librsvg2-dev`、`libxdo-dev` — 托盘图标、SVG 与输入支持

```bash
# 前置要求：Rust 1.85+、Node.js 20+、Python 3.12+（见第 3 步）
cargo install tauri-cli --version "^2"

# 1. 构建前端（必须 — Tauri 将 web/dist/ 打包进应用）
cd web
npm install
npm run build    # 输出到 web/dist/
cd ..

# 2. 构建桌面应用（在项目根目录执行）
cargo tauri build

# 输出：
#   target/release/bundle/dmg/Jcowork_0.2.11_aarch64.dmg       (macOS)
#   target/release/bundle/msi/Jcowork_0.2.11_x64_en-US.msi     (Windows)
#   target/release/jcowork-desktop                             (Linux，默认构建)
#   target/release/bundle/deb/Jcowork_0.2.12_amd64.deb         (Linux，使用 --bundles deb)

# 3. 安装 Python 运行环境（首次使用前执行一次，联网搜索、PDF 解析、Docling 服务必需）
bash scripts/setup-python.sh                                          # Linux / macOS
# powershell -ExecutionPolicy Bypass -File scripts\setup-python.ps1   # Windows
```

> **重要：** 执行 `cargo tauri build` 前务必先在 `web/` 目录下运行 `npm run build`。Tauri 会将 `web/dist/` 复制到应用包中 — 如果 dist 目录过期或缺失，桌面应用将显示白屏。

> **注意 — Linux 构建：** `tauri.conf.json` 中声明的打包目标（`dmg`、`app`、`msi`、`nsis`）仅适用于 macOS/Windows，因此在 Ubuntu 上直接运行 `cargo tauri build` 只会编译出可执行文件 `target/release/jcowork-desktop`，不会生成安装包；在项目根目录用 `./target/release/jcowork-desktop` 启动即可。如需生成 Debian 安装包，请运行 `cargo tauri build --bundles deb`（输出：`target/release/bundle/deb/Jcowork_0.2.12_amd64.deb`）。

> **注意：** 桌面应用需要在 `.env` 中配置至少一个 LLM API Key。Docling PDF 解析服务为可选，如可用会自动连接。
>
> **重要 — Python 运行环境：** 桌面应用的二进制本身仅运行 Rust 代码；联网搜索、PDF 解析和 Docling 服务均由 Python 脚本驱动，依赖第 3 步创建的 `~/.jcowork/venv` 虚拟环境（要求 Python 3.12+，安装 `beautifulsoup4`、`playwright`、`pdftext`、`docling`、`sentence-transformers`，并下载 Playwright 所需的 Chromium 浏览器，首次约 300MB）。未执行第 3 步时，联网搜索会报错 `ModuleNotFoundError: No module named 'bs4'`。
>
> 由于该虚拟环境位于应用数据目录内，**删除或重建 `~/.jcowork` 目录会将其一并删除**。此时重新运行安装脚本并重启应用即可恢复。详细说明与验证方式见[配置 Python 环境](#3-配置-python-环境用于网页搜索和-pdf-解析)。

**桌面应用架构：**

桌面应用将完整的 Axum 后端嵌入到 Tauri 前端同一个二进制文件中。启动流程：
1. Axum 服务器在 `127.0.0.1:3000` 启动（带 TCP 就绪检查）
2. WebView 通过 Tauri 的 `custom-protocol`（`tauri://localhost`）加载前端
3. 前端自动检测 Tauri 环境，将所有 API/WebSocket 请求路由到 `http://localhost:3000`

无需单独启动服务进程 — 所有功能集成在单一应用包中。

## 快速开始

### 前置要求

- **Rust** 1.85+（edition 2024）— `rustup` 会通过 `rust-toolchain.toml` 自动安装
- **Node.js** 20+（前端开发）
- **Python** 3.12+（网页搜索和 PDF 解析工具）
- **SQLite** 3.35+（需 FTS5 支持，通常已内置）
- 至少一个 **LLM API Key**（DeepSeek、Qwen、Moonshot、OpenRouter 等）

<details>
<summary>Ubuntu 24.04 一键安装系统依赖</summary>

```bash
sudo apt-get update && sudo apt-get install -y build-essential pkg-config libssl-dev python3 python3-venv nodejs npm
```

- `build-essential` + `pkg-config` + `libssl-dev` — Rust 编译所需（openssl-sys）
- `python3` + `python3-venv` — Python 运行时和虚拟环境支持
- `nodejs` + `npm` — 前端构建

</details>

<details>
<summary>Windows 11 安装说明</summary>

- 安装 [Python 3.12+](https://www.python.org/downloads/)（勾选 "Add to PATH"）
- 安装 [Node.js 18+](https://nodejs.org/)（包含 npm）
- 安装 [Rust（via rustup）](https://www.rust-lang.org/tools/install) — Windows 安装程序自带 MSVC 构建工具
- 或手动安装 Visual Studio Build Tools：`winget install Microsoft.VisualStudio.2022.BuildTools --override '--add Microsoft.VisualStudio.Workload.VCTools --quiet'`

</details>

### 1. 安装 Rust

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source ~/.cargo/env
# rust-toolchain.toml 会在构建时自动选择 Rust 1.85
```

### 2. 配置环境变量

```bash
cp .env.example .env
# 编辑 .env，填入你的 API Key：
#   DEEPSEEK_API_KEY=sk-your-key
#   QWEN_API_KEY=sk-your-key
#   MOONSHOT_API_KEY=sk-your-key
#   # 或 OPENROUTER_API_KEY=sk-your-key
# 设置默认模型：
#   JCWORK_DEFAULT_MODEL=moonshot:kimi-k2.6
```

### 3. 配置 Python 环境（用于网页搜索和 PDF 解析）

> **前置必选：** `web_search`（联网搜索）工具依赖 `~/.jcowork/venv` 下的 Python 虚拟环境。**首次使用联网搜索前必须先运行本步骤**，否则搜索工具无法启动，Agent 会报错“网络搜索工具遇到技术问题”。周期任务中如果包含联网搜索需求，同样依赖此环境。

**Linux / macOS：**
```bash
make setup-python
```

**Windows (PowerShell)：**
```powershell
powershell -ExecutionPolicy Bypass -File scripts\setup-python.ps1
```

此命令会创建 Python 虚拟环境，包含：
- **beautifulsoup4** 和系统 **curl** — 并行检索搜狗、必应和 360，提取网页摘录。时效性问题会增加资讯检索，本地 Docling 可用时会参与语义排序。
- **pdftext** — 离线 PDF 文本提取，用于报告解析

脚本还会自动下载 Playwright 所需的 Chromium 浏览器（约 300MB），首次执行请保持网络畅通，耗时取决于网速。

**验证安装：**
```bash
# Linux / macOS
~/.jcowork/venv/bin/python scripts/web_search.py "测试" 1
# Windows (PowerShell)
& "$env:USERPROFILE\.jcowork\venv\Scripts\python.exe" scripts\web_search.py "测试" 1
# 预期输出：包含 title/url 字段的 JSON 数组
```

> **故障排查：** 若 Agent 搜索时报错（`web_search: failed to spawn process` 或 `ModuleNotFoundError: No module named 'bs4'`），说明 Python 环境缺失或损坏 —— 常见于删除或重建 `~/.jcowork` 应用数据目录后（`~/.jcowork/venv` 虚拟环境位于该目录内，会被一并删除）。重新运行上述安装脚本并重启应用即可恢复。

### 4. 启动 Docling 服务（用于文档解析与语义搜索）

Docling 服务是 PDF 文档解析和语义搜索的必需组件。直接使用 Python 运行：

```bash
# 激活 Python 虚拟环境（由 make setup-python 创建）
source ~/.jcowork/venv/bin/activate  # Linux/macOS
# 或
.\.jcowork\venv\Scripts\activate     # Windows

# 启动 Docling 服务
cd services/docling
python app.py
```

服务将启动在 `http://localhost:50060`，你应该看到：
```
Loading Docling converter...
Docling converter loaded.
Loading embedding model: paraphrase-multilingual-MiniLM-L12-v2
Embedding model loaded.
INFO:     Uvicorn running on http://0.0.0.0:50060
```

#### 验证 Docling 服务

```bash
# 健康检查
curl http://localhost:50060/health

# 预期响应：
# {"status":"ok","docling_loaded":true,"embedding_loaded":true,"embedding_model":"paraphrase-multilingual-MiniLM-L12-v2","embedding_dim":384}
```

#### 配置

| 环境变量 | 默认值 | 说明 |
|----------|--------|------|
| `DOCLING_SERVICE_URL` | `http://localhost:50060` | Docling 服务端点 |
| `EMBEDDING_DIM` | `384` | 嵌入向量维度 |
| `EMBEDDING_MODEL` | `paraphrase-multilingual-MiniLM-L12-v2` | Sentence transformers 模型 |

> **注意：** Docling 服务首次运行时会下载嵌入模型（约 80MB）。后续启动更快，因为模型已缓存。

### 5. 构建与运行（开发模式）

```bash
# 构建所有 crate
make build

# 初始化数据目录
make setup

# 启动服务器
make run
# 服务器运行在 http://localhost:3000
```

### 6. 前端（开发模式）

前端是基于 React + Vite + TypeScript 的 SPA，位于 `web/` 目录。

```bash
cd web
npm install
npm run dev
# 开发服务器运行在 http://localhost:5173
# API 请求自动代理到后端 :3000
```

**可用脚本：**

| 命令 | 说明 |
|------|------|
| `npm run dev` | 启动 Vite 开发服务器，支持热更新（端口 5173） |
| `npm run build` | 生产构建 → 输出到 `web/dist/` |
| `npm run preview` | 本地预览生产构建结果 |
| `npm run lint` | 运行 ESLint 检查源代码 |

> **开发流程：** 开发时需同时运行 `make run`（后端 :3000）和 `npm run dev`（前端 :5173）。Vite 代理会将 `/api/*` 和 `/api/ws` 转发到后端。
>
> 构建桌面应用前，必须先运行 `npm run build` — Tauri 会将 `web/dist/` 打包进最终产品。

### 7. 验证

```bash
# 健康检查
curl http://localhost:3000/api/health

# 查看已注册的提供者
curl http://localhost:3000/api/providers

# 获取短信验证码。未配置 JCWORK_SMS_* 时走 dev 通道，
# 验证码只打印在服务端日志里，不会真正发送短信。
curl -X POST http://localhost:3000/api/auth/sms/send \
  -H "Content-Type: application/json" \
  -d '{"phone":"13800000000"}'
# → {"expires_in":300,"resend_after":60}   （响应里永远不含验证码）

# 用服务端日志里的验证码登录（返回 JWT token）
# 未注册的手机号验证通过后会自动建号
curl -X POST http://localhost:3000/api/auth/sms/login \
  -H "Content-Type: application/json" \
  -d '{"phone":"13800000000","code":"123456"}'
```

## 测试

### 单元测试

```bash
# 运行所有 crate 的单元测试
make test

# 或直接使用 cargo：
cargo test --workspace

# 运行特定 crate 的测试
cargo test -p jcowork-storage
cargo test -p jcowork-memory
cargo test -p jcowork-gateway
```

### 各 Crate 测试内容

| Crate | 测试范围 |
|-------|---------|
| `jcowork-storage` | 数据库创建、每用户连接池、文件操作、路径穿越防护 |
| `jcowork-memory` | 记忆保存/召回/搜索、FTS5 全文检索 |
| `jcowork-skills` | 技能 CRUD、patch 版本控制、frontmatter 解析 |
| `jcowork-gateway` | JWT 创建/验证、Argon2 密码哈希/验证、手机号规范化、短信登录与绑定 |
| `jcowork-agent` | PromptBuilder 组装、注入扫描 |
| `jcowork-tools` | ToolRegistry 分发、schema 生成 |

### 集成测试

```bash
# 用 DeepSeek 测试 key 启动服务器
DEEPSEEK_API_KEY=sk-test JCWORK_PORT=3001 cargo run --bin jcowork &

# 测试认证流程 —— dev 短信通道会把验证码打印到服务端日志
curl -s -X POST http://localhost:3001/api/auth/sms/send \
  -H "Content-Type: application/json" \
  -d '{"phone":"13800000000"}'

TOKEN=$(curl -s -X POST http://localhost:3001/api/auth/sms/login \
  -H "Content-Type: application/json" \
  -d '{"phone":"13800000000","code":"<服务端日志里的验证码>"}' | jq -r '.token')

echo "获取到 token: $TOKEN"

# 测试聊天接口
curl -X POST http://localhost:3001/api/chat \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $TOKEN" \
  -d '{"message":"你好，你是谁？"}'

# 停止服务器
kill %1
```

### WebSocket 测试

```bash
# 使用 wscat
npm install -g wscat
wscat -c ws://localhost:3000/api/ws/YOUR_USER_ID

# 发送消息
> {"content":"你好 Agent！"}
```

### 代码检查与格式化

```bash
# 检查格式
make fmt

# 自动修复格式
make fmt-fix

# 运行 clippy 代码检查
make clippy

# 类型检查（不编译）
make check
```

## 部署

### 部署流程

```
1. 编辑 providers.json  → 添加/修改提供者和模型
2. 编辑 .env           → 设置需要启用的提供者的 API Key
3. 构建后端             → cargo build --release （或 make build）
4. 构建前端             → cd web && npm install && npm run build
5. 部署                → 复制二进制、providers.json、.env 和 web/dist/
6. 重启                → 重启服务以加载新配置
```

### 修改配置

**添加新的 LLM 提供者或模型**（使用外部 providers.json 时无需重新编译）：

1. 编辑 `providers.json` — 添加或修改提供者条目
2. 在 `.env` 中添加 API Key（如 `NEWPROVIDER_API_KEY=sk-xxx`）
3. 重启服务器：`kill $(pgrep -f 'target/release/jcowork') && ./target/release/jcowork &`
4. 验证：`curl http://localhost:3000/api/providers`

**修改 API Key 或默认模型**：

1. 编辑 `.env`
2. 重启服务器
3. 无需重新构建

**修改 Rust 源代码**：

1. 编辑源代码文件
2. 重新构建：`cargo build --release`
3. 重启服务器

### providers.json 文件搜索顺序

服务器按以下顺序搜索 `providers.json`：

1. `./providers.json` — 当前工作目录
2. `./config/providers.json` — 配置子目录
3. `/etc/jcowork/providers.json` — 系统配置（Linux）

文件必须存在于以上某个位置；如果找不到 providers.json，服务器将启动失败。

### 方式一：原生二进制

```bash
# 构建后端（release）
cargo build --release

# 构建前端（生产环境）
cd web
npm install
npm run build    # 输出目录：web/dist/
cd ..

# 部署：复制以下文件到服务器
scp target/release/jcowork user@server:/opt/jcowork/
scp providers.json user@server:/opt/jcowork/
scp .env user@server:/opt/jcowork/.env
scp -r web/dist user@server:/opt/jcowork/web/dist
```

在服务器上，需要分别启动**后端**和**Web前端**：

#### 第1步：启动后端

```bash
cd /opt/jcowork
./jcowork
# 后端监听 http://0.0.0.0:3000
```

#### 第2步：使用 nginx 提供 Web 前端服务

安装 nginx（如未安装）：

```bash
# Ubuntu/Debian
sudo apt install nginx

# CentOS/RHEL
sudo yum install nginx
```

创建 nginx 配置文件：

```bash
sudo nano /etc/nginx/conf.d/jcowork.conf
```

粘贴以下配置（完整配置见下方[反向代理](#反向代理nginx)）：

```nginx
server {
    listen 80;
    server_name your-domain.com;  # 改为你的域名或 IP

    root /opt/jcowork/web/dist;
    index index.html;

    location /api/ {
        proxy_pass http://127.0.0.1:3000;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_read_timeout 86400;
    }

    location / {
        try_files $uri $uri/ /index.html;
    }
}
```

启用并启动 nginx：

```bash
# 测试配置
sudo nginx -t

# 启动 nginx
sudo systemctl enable nginx
sudo systemctl start nginx

# 修改配置后重新加载：
sudo systemctl reload nginx
```

现在可以在浏览器中访问 `http://your-domain.com`。

#### 前端开发模式 vs 生产模式

| 模式 | 命令 | 访问地址 | 启动方式 |
|------|------|---------|----------|
| 开发 | `cd web && npm run dev` | `http://localhost:5173` | Vite 开发服务器（热更新，自动代理 API） |
| 生产 | `npm run build` + nginx | `http://your-domain/` | nginx 提供静态文件 + 代理 API |

开发模式下，只需在 `web/` 目录下运行 `npm run dev` —— Vite 自动处理热更新并将 `/api` 代理到后端 3000 端口。
生产模式下，构建后的静态文件（`web/dist/`）由 nginx 提供服务，同时 nginx 将 `/api` 请求代理到后端。

### 方式二：systemd 服务（Linux）

创建 `/etc/systemd/system/jcowork.service`：
```ini
[Unit]
Description=Jcowork Agent Server
After=network.target

[Service]
Type=simple
User=jcowork
WorkingDirectory=/opt/jcowork
ExecStart=/opt/jcowork/jcowork
Environment=JCWORK_HOST=0.0.0.0
Environment=JCWORK_PORT=3000
Environment=JCWORK_DATA_DIR=/var/lib/jcowork/data
EnvironmentFile=/etc/jcowork/env
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
```

```bash
sudo useradd -r -s /bin/false jcowork
sudo mkdir -p /var/lib/jcowork/data
sudo chown jcowork:jcowork /var/lib/jcowork/data
sudo cp target/release/jcowork /opt/jcowork/
sudo cp providers.json /opt/jcowork/
sudo cp -r web/dist /opt/jcowork/web/dist
sudo cp .env /etc/jcowork/env
sudo systemctl enable jcowork
sudo systemctl start jcowork

# 修改配置后重启：
sudo systemctl restart jcowork

# 查看日志：
journalctl -u jcowork -f
```

### 反向代理（nginx）

nginx 配置负责提供前端静态文件，并将 API/WebSocket 请求代理到后端：

```nginx
server {
    listen 80;
    server_name jcowork.example.com;

    # 前端静态文件
    root /opt/jcowork/web/dist;
    index index.html;

    # API 和 WebSocket 代理 → 后端
    location /api/ {
        proxy_pass http://127.0.0.1:3000;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_read_timeout 86400;  # WebSocket 长连接
    }

    # SPA 回退：其他路由 → index.html
    location / {
        try_files $uri $uri/ /index.html;
    }
}
```

## 配置参考

所有配置通过环境变量设置：

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `JCWORK_HOST` | `0.0.0.0` | 服务器绑定地址 |
| `JCWORK_PORT` | `3000` | 服务器绑定端口 |
| `JCWORK_DATA_DIR` | `~/.jcowork/data` | 数据目录（每用户数据库和工作空间） |
| `JCWORK_JWT_SECRET` | `change-me-in-production` | JWT 签名密钥（生产环境务必修改！） |
| `JCWORK_TOKEN_DURATION_HOURS` | `24` | JWT token 有效期（小时） |
| `JCWORK_SMS_PROVIDER` | `auto` | 短信通道：`auto`、`aliyun` 或 `dev`（dev 只把验证码写进服务端日志，不真正发送） |
| `JCWORK_SMS_ACCESS_KEY_ID` | （空） | 阿里云短信 AccessKey ID |
| `JCWORK_SMS_ACCESS_KEY_SECRET` | （空） | 阿里云短信 AccessKey Secret |
| `JCWORK_SMS_SIGN_NAME` | （空） | 阿里云短信签名 |
| `JCWORK_SMS_TEMPLATE_CODE` | （空） | 阿里云短信模板 CODE（模板需接受一个 `code` 变量） |
| `JCWORK_SMS_DAILY_GLOBAL_CAP` | `500` | 全进程每个 UTC 日的发送上限，防短信盗刷的主要防线 |
| `JCWORK_SMS_ALLOW_REGISTER` | `true` | 设为 `false` 即邀请制：未注册号码直接拒绝，不再自动开户 |
| `JCWORK_MAIL_PROVIDER` | `auto` | 邮件通道：`auto`、`smtp` 或 `dev`（dev 只把重置验证码与注册凭据邮件写进服务端日志，不真正发送）。也可登录后在「设置 → 邮件登录」中配置，已存储的配置优先于这些变量 |
| `JCWORK_SMTP_HOST` | （空） | SMTP 服务器地址，任意邮件服务商均可（阿里云邮件推送、Gmail、SendGrid 等） |
| `JCWORK_SMTP_PORT` | `587` | `465` 为隐式 TLS；`587`/`25` 为 STARTTLS |
| `JCWORK_SMTP_USERNAME` | （空） | SMTP 用户名 |
| `JCWORK_SMTP_PASSWORD` | （空） | SMTP 密码 |
| `JCWORK_SMTP_FROM` | （空） | 发件地址（重置验证码、注册凭据邮件） |
| `JCWORK_MAIL_DAILY_GLOBAL_CAP` | `500` | 全进程每个 UTC 日的邮件发送上限（重置验证码与注册凭据邮件），与短信上限相互独立 |
| `JCWORK_MAIL_ALLOW_REGISTER` | `true` | 设为 `false` 关闭邮箱注册；已有邮箱账号仍可正常登录 |
| `JCWORK_ADMIN_PHONE` | （空） | 启动时为 admin 绑定手机号，使其可同时用短信登录；填 `clear` 表示解绑 |
| `JCWORK_ADMIN_BOOTSTRAP_PASSWORD` | （空） | admin 初始密码，首次登录会被要求更换；仅在首次创建该账号时生效 |
| `JCWORK_DEFAULT_MODEL` | `moonshot:kimi-k2.6` | 默认 LLM 模型（`provider:model` 格式） |
| `DEEPSEEK_API_KEY` | （空） | DeepSeek API Key |
| `QWEN_API_KEY` | （空） | 通义千问 API Key |
| `MOONSHOT_API_KEY` | （空） | Moonshot / Kimi K2.x API Key |
| `OPENROUTER_API_KEY` | （空） | OpenRouter API Key |
| `<PROVIDER>_BASE_URL` | （预设） | 覆盖任意 Provider 的基础 URL |
| `JCWORK_IDLE_TIMEOUT` | `300` | UserActor 空闲超时时间（秒） |

## 支持的 LLM 提供者

所有提供者均使用 OpenAI 兼容的 Chat Completion API，共享同一套流式传输基础设施。
提供者和模型定义从 `providers.json` 加载（见 [providers.json 搜索顺序](#providersjson-文件搜索顺序)）。

| 提供者 | 环境变量 | 默认模型 | 上下文长度 | API 地址 |
|--------|---------|---------|-----------|----------|
| **DeepSeek** | `DEEPSEEK_API_KEY` | `deepseek-v4-flash` | 64K | `api.deepseek.com` |
| **Qwen** | `QWEN_API_KEY` | `qwen3.6-plus` | 131K | `dashscope.aliyuncs.com/compatible-mode/v1` |
| **Moonshot** | `MOONSHOT_API_KEY` | `kimi-k2.5` | 256K | `api.moonshot.cn/v1` |
| OpenRouter | `OPENROUTER_API_KEY` | `anthropic/claude-3.5-sonnet` | 200K | `openrouter.ai/api/v1` |
| 本地/Ollama | （无需 key） | `qwen3.5:35b-a3b` | 32K | `localhost:11434/v1` |

### 模型选择

使用 `provider:model` 格式选择模型：

```
deepseek:deepseek-v4-flash   # DeepSeek V4 Flash
qwen:qwen3.6-plus            # 通义千问 Qwen3.6 Plus
moonshot:kimi-k2.6           # Moonshot Kimi K2.6
openrouter:anthropic/claude-3.5-sonnet  # 通过 OpenRouter
local:qwen3.5:35b-a3b        # 本地 Ollama
```

提供者在 API Key 环境变量非空时自动注册。服务器启动时会打印已注册的提供者列表。

### 添加自定义提供者

添加新提供者只需编辑 `providers.json`：

```json
{
  "id": "my-provider",
  "name": "我的自定义提供者",
  "env_key": "MY_PROVIDER_API_KEY",
  "base_url": "https://api.my-provider.com/v1",
  "default_model": "my-model-v1",
  "context_length": 128000,
  "models": [
    { "id": "my-model-v1", "name": "My Model V1", "context_length": 128000 },
    { "id": "my-model-v2", "name": "My Model V2", "context_length": 256000 }
  ]
}
```

然后在 `.env` 中添加 API Key 并重启服务器即可，无需重新编译。

## 飞书（Lark）机器人接入

Jcowork 支持飞书作为 Web UI 之外的输入渠道。每个用户可以配置自己的飞书机器人，让飞书上的联系人与自己的 AI Agent 对话。

### 工作原理

1. 每个 jcowork 用户在 **设置** 页面配置自己的飞书自建应用
2. 当有人在飞书上给机器人发消息时，事件通过 Webhook 传递到 Jcowork
3. Jcowork 通过事件头中的 `app_id` 匹找到对应的 jcowork 用户
4. 消息经过完整的 Agent 循环处理（包含该用户的记忆、技能、工具、提醒）
5. Agent 的回复作为飞书消息返回

### 配置步骤

1. **创建飞书自建应用** — 在[飞书开放平台](https://open.feishu.cn/app)创建应用
   - 启用「机器人」能力
   - 在**权限管理**中，开通 `im:message`（接收消息）和 `im:message:send_as_bot`（发送消息）

2. **配置事件订阅地址**
   - 在应用的**事件订阅**页面，设置请求地址为：
     ```
     https://你的jcowork域名/api/feishu/event
     ```
   - 订阅事件：`im.message.receive_v1`
   - 飞书会发送验证请求来确认 URL 有效性，Jcowork 会使用你配置的 Verification Token 自动完成验证

3. **在 Jcowork 中配置**
   - 登录 Jcowork Web 界面
   - 进入 **Settings** → **Feishu Integration**
   - 填写：
     - **App ID** — 来自飞书开放平台（如 `cli_xxxxx`）
     - **App Secret** — 来自飞书开放平台
     - **Verification Token** — 来自事件订阅页面
     - **Encrypt Key**（可选）— 如果开启了事件加密
   - 点击 **Save**

4. **开始对话** — 在飞书上给机器人发消息，Agent 会使用你配置的模型、记忆和技能来回复

### 按用户隔离架构

- 每个 jcowork 用户配置**自己的**飞书应用，无需共享凭据
- 飞书消息通过 `app_id` 匹找到对应的 jcowork 用户
- 飞书渠道支持所有按用户功能：记忆、技能、提醒、自定义 Agent 身份
- 受技能门控的工具（如 `web_search`）仅在用户启用对应技能后可用

### API 端点

| 方法 | 路径 | 认证 | 说明 |
|------|------|------|------|
| POST | `/api/feishu/event` | 无 | 飞书事件回调（Webhook） |
| GET | `/api/feishu/config` | 需要 | 获取当前用户的飞书配置 |
| PUT | `/api/feishu/config` | 需要 | 保存/更新飞书配置 |
| DELETE | `/api/feishu/config` | 需要 | 删除飞书配置 |

### 通过 Web UI 配置

飞书配置通过 Web 设置页面按用户管理，无需设置环境变量。

## 文档索引与语义搜索

Jcowork 支持自动文档索引和语义搜索。上传 PDF 或 Markdown 文档到工作空间后，系统会自动解析并建立索引，实现智能检索。

### 工作原理

1. **文档上传** — 在文档页面上传 PDF 或 Markdown 文件
2. **自动解析** — PDF 使用 [Docling](https://github.com/DS4SD/docling)（IBM 文档理解库）解析为结构化 Markdown，保留表格和图片
3. **向量索引** — 文档分块后通过本地 sentence-transformers 模型生成嵌入向量，存入 SQLite 用于语义搜索
4. **智能检索** — 提问时系统通过向量相似度搜索检索相关文档片段

### 架构

```
┌─────────────────────────────────────────────────────────┐
│                   文档处理流水线                           │
├─────────────────────────────────────────────────────────┤
│  PDF 上传 → Docling 服务 → Markdown + 表格              │
│                                    ↓                     │
│                    文档分块器（按标题/表格）               │
│                                    ↓                     │
│              嵌入服务（sentence-transformers）            │
│                                    ↓                     │
│              SQLite 向量存储（BLOB + 余弦相似度）         │
└─────────────────────────────────────────────────────────┘
```

### 组件

| 组件 | 说明 |
|------|------|
| **Docling 服务** | Python FastAPI 服务，运行在 50060 端口，处理 PDF→Markdown 转换 |
| **嵌入服务** | Docling 服务的一部分，使用 `paraphrase-multilingual-MiniLM-L12-v2` 生成 384 维向量 |
| **文档分块器** | Rust 模块，按标题和表格将 Markdown 拆分为块 |
| **向量存储** | SQLite 表（`doc_chunks`、`chunk_embeddings`），支持 FTS5 回退 |
| **文档检索工具** | Agent 工具，用于文档分块的语义搜索 |

### 部署

Docling 服务作为 Python FastAPI 服务器运行：

```bash
# 激活 Python 虚拟环境
source ~/.jcowork/venv/bin/activate  # Linux/macOS
.\.jcowork\venv\Scripts\activate     # Windows PowerShell

# 启动服务
cd services/docling
python app.py
```

服务将运行在 `http://localhost:50060`。

### 配置

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `DOCLING_SERVICE_URL` | `http://localhost:50060` | Docling 服务端点 |
| `EMBEDDING_DIM` | `384` | 嵌入向量维度 |
| `EMBEDDING_MODEL` | `paraphrase-multilingual-MiniLM-L12-v2` | Sentence transformers 模型 |

### 使用方式

当你在聊天中附加文档时，系统会自动：
1. 检索文档的完整内容（最多 15,000 字符）
2. 作为参考资料注入 LLM 上下文
3. LLM 可直接基于文档内容回答问题

对于较长文档或更精确的检索，LLM 还可使用 `doc_retrieve` 工具对文档分块进行语义搜索。

## 认证与登录方式

两种凭据并存：手机号 + 短信验证码（原有流程），或邮箱 + 密码（为没有
大陆手机号的用户准备的替代方案）。旧的用户名密码接口
（`/api/auth/register`、`/api/auth/forgot-password`、`/api/auth/reset-password`）
已不再存在。

**普通账号。** `POST /api/auth/sms/send` 下发验证码，`POST /api/auth/sms/login`
用验证码换取 JWT。验证通过但尚未注册的手机号会当场自动建号，显示名称取号码后四位
（如 `用户1111`），可在「设置 → 账号资料」中自行修改。验证码一次性有效、5 分钟过期，
且永远不会出现在任何 HTTP 响应里 —— 使用 `dev` 短信通道时，唯一能读到它的地方是服务端日志。

**邮箱账号。** `POST /api/auth/email/register` 凭图形验证码加自选密码（8–128 位）
完成注册并直接登录：`GET /api/auth/captcha` 现场签发图形验证码（答案不分大小写、
5 分钟过期、无论对错验证一次即作废），显示名称取邮箱 `@` 前的部分。注册不再要求
邮件验证码，因此**不再证明邮箱控制权** —— 取而代之，服务端会把账号和密码寄到该
邮箱作为留存，响应中的 `email_sent` 标明这封邮件是否发出；发送失败不回滚注册，
账号直接可用，且这封凭据邮件与普通邮件一样受节流（每地址 60 秒冷却、每日 10 封，
并计入每日邮件总配额）。若你莫名收到这样一封注册邮件，随时可通过下方的找回密码
流程夺回该邮箱对应的账号。之后用 `POST /api/auth/email/login` 登录；忘记密码时用
`POST /api/auth/password/reset` 凭邮件验证码重置 —— 验证码由 `POST /api/auth/email/send`
下发，该接口从此只服务找回密码。验证码规则与短信完全一致 —— 一次性有效、5 分钟
过期、绝不进 HTTP 响应；发送接口对任何语法合法的邮箱返回完全相同的响应，无法用来
探测账号是否存在。注册接口对已注册邮箱返回 409，但必须先消耗一个图形验证码 ——
这是放弃邮件验证码确权后有意的取舍。将 `JCWORK_MAIL_ALLOW_REGISTER` 设为 `false`
可关闭邮箱注册（不影响短信注册）。

**管理员引导登录。** `admin` 账号带有公开的初始密码（`admin123`，首次创建时可用
`JCWORK_ADMIN_BOOTSTRAP_PASSWORD` 覆盖），否则全新实例无从进入。`POST /api/auth/login`
只对管理员开放 —— 其他账号即便持有正确密码也会被拒，且响应与密码错误完全一致。
引导登录成功会返回 `must_change_password: true`，前端随即展示一个无法跳过的改密页面，
新密码自此成为该账号的长期登录方式（绑定手机号不再使密码登录失效）。
可选配置 `JCWORK_ADMIN_PHONE`：服务启动时就把手机号绑定好，短信登录与密码登录并行可用，
它不会关闭任何登录方式。注意：改密之前签发的引导令牌在自然过期前（默认 24 小时）仍然有效，
因为库里没有可用于吊销的令牌版本字段。全新安装的引导流程在改密之后还有一幕邮件配置页
（见下方「邮件通道门禁」）。

**初始密码未改时的锁定。** 处于 `must_change_password` 状态时，除 `/api/profile` 与
`/api/profile/password` 之外的所有接口都返回 `403 {"code":"password_change_required"}`。

**邮件通道门禁。** 全新部署往往没有 SMTP 凭据 —— 桌面端根本没有 `.env` 文件 ——
因此 `JCWORK_MAIL_PROVIDER=auto` 会落到只写日志的 `dev` 兜底。管理员通过改密门禁后，
下一个请求返回 `must_configure_mail: true`，前端展示邮件配置页；通道配置完成之前，
除 `/api/profile`、`/api/admin/mail` 与 `/api/admin/mail/test` 之外的所有接口都返回
`403 {"code":"mail_config_required"}`。两条出路都能立即解除门禁：保存可用的 SMTP 配置
（存入 SQLite、不重启即生效，且自下次启动起优先于环境变量），或明确声明「暂不启用邮件
登录」（`provider=dev`，验证码只写服务端日志）。在 `.env` 里显式声明
`JCWORK_MAIL_PROVIDER=dev` 同样视为已声明 —— 门禁只针对 auto→dev 的**未配置**兜底，
因此不会把任何管理员永久锁死。普通用户永远不经过此门禁：他们无法在配置页自救。
邮件通道已配置（或已显式声明 dev）的既有部署不会看到这个页面。

**升级前的老管理员。** 强制绑定手机号时代的部署里，admin 的密码哈希已被替换为不可解析的
哨兵值。无需数据迁移：密码登录对其直接失败，下次短信验证码登录会返回
`must_change_password: true`，强制设置一次密码后，密码登录即永久恢复。

**存量账号。** 短信时代之前创建的账号既没有手机号也没有邮箱，无法登录（密码登录仅对
管理员开放），数据未做迁移。管理员需要在「用户管理」中为其分配手机号
（`POST /api/admin/users/{id}/phone`），或将其删除。这类账号若还持有升级前的旧令牌，
令牌仍然可用 —— 联系方式门禁已随本次改造移除。

**公开账号。** 把自己的账号设为公开，原先是注册表单上的一个勾选项。注册表单已经移除，
因此 `is_public` 现在只能由管理员修改（`POST /api/admin/users/{id}/public`）。

**冒烟脚本。** `scripts/smoke_mp_client.js` 与 `scripts/smoke_mp_page.js` 无法再自行注册账号，
改为从 `JCWORK_SMOKE_TOKEN` 读取预先签发的令牌，缺失时以非零码退出。
令牌的获取步骤写在这两个脚本的文件头部注释里。

## API 参考

### 认证

| 方法 | 路径 | 说明 |
|------|------|------|
| POST | `/api/auth/sms/send` | 发送短信验证码（响应中永远不含验证码） |
| POST | `/api/auth/sms/login` | 验证码登录；未注册的号码自动建号 |
| GET | `/api/auth/captcha` | 签发注册用图形验证码（一次性，5 分钟过期） |
| POST | `/api/auth/email/send` | 发送邮件验证码（仅找回密码使用） |
| POST | `/api/auth/email/register` | 图形验证码门槛的邮箱 + 密码注册；寄出账号密码邮件并返回 `email_sent` |
| POST | `/api/auth/email/login` | 邮箱 + 密码登录 |
| POST | `/api/auth/password/reset` | 凭邮件验证码重置密码 |
| POST | `/api/auth/login` | 仅管理员的密码登录；引导门禁生效期间返回 `must_change_password` / `must_configure_mail` |
| GET | `/api/profile` | 自己的用户名、掩码手机号/邮箱、`phone_bound`、`email_bound`、`is_admin`、`must_change_password`、`must_configure_mail` |
| POST | `/api/profile/phone` | 用验证码绑定或更换自己的手机号 |
| POST | `/api/profile/password` | 设置自己的新密码（管理员引导门禁） |
| PUT | `/api/profile/username` | 修改自己的显示名称 |
| GET | `/api/admin/mail` | 读取生效中的邮件通道配置（脱敏；SMTP 密码永不返回） |
| PUT | `/api/admin/mail` | 合并更新邮件通道：存入 SQLite、就地重建、无需重启 |
| DELETE | `/api/admin/mail` | 清除已存储的配置；`JCWORK_MAIL_*` 环境变量重新生效 |
| POST | `/api/admin/mail/test` | 通过当前通道发送测试邮件（仅管理员，受节流限制） |
| POST | `/api/admin/users/{id}/phone` | 管理员为用户分配手机号 |
| DELETE | `/api/admin/users/{id}/phone` | 管理员解除用户手机号 |

### 聊天

| 方法 | 路径 | 说明 |
|------|------|------|
| POST | `/api/chat` | 发送消息，获取回复 |
| WS | `/api/ws/{user_id}` | WebSocket 流式聊天 |

### 数据

| 方法 | 路径 | 说明 |
|------|------|------|
| GET | `/api/sessions` | 列出用户会话 |
| GET | `/api/skills` | 列出用户技能 |
| POST | `/api/skills` | 创建技能 |
| GET | `/api/memory` | 列出用户记忆 |
| GET | `/api/health` | 健康检查 |

### 周期任务

| 方法 | 路径 | 认证 | 说明 |
|------|------|------|------|
| POST | `/api/cron-jobs` | 需要 | 创建周期任务（指定名称、Prompt、模型、频次） |
| GET | `/api/cron-jobs/{id}/results` | 需要 | 获取指定任务的执行结果列表 |
| POST | `/api/cron-jobs/{id}/results` | 需要 | 存储任务执行结果 |

## Agent 工具

Jcowork Agent 内置了 LLM 在对话中可自动调用的工具，无需特殊语法，自然语言即可触发。

### 提醒（一次性）

在指定时间设置一次性提醒，到点后自动推送通知。

| 工具 | 说明 |
|------|------|
| `reminder_add` | 设置一次性提醒 |
| `reminder_list` | 列出所有未触发的提醒 |
| `reminder_remove` | 按 ID 取消提醒 |

**示例：**

```
你: 提醒我下午3点开会
Agent: 🔔 提醒已设置！下午3:00我会提醒你：开会

[下午3点，你收到推送通知：]
🔔 Reminder: 开会
```

### 定时任务（周期性 Cron）

使用标准 cron 表达式（5字段：分 时 日 月 周）设置周期性定时任务。

| 工具 | 说明 |
|------|------|
| `cron_add` | 创建周期性定时任务 |
| `cron_list` | 列出所有定时任务 |
| `cron_remove` | 按 ID 删除定时任务 |

**Cron 表达式示例：**

| 表达式 | 含义 |
|--------|------|
| `0 9 * * *` | 每天早上9点 |
| `0 9 * * 1-5` | 工作日早上9点 |
| `0 9 * * 1` | 每周一早上9点 |
| `*/30 * * * *` | 每30分钟 |
| `0 8,18 * * *` | 每天早8点和晚6点 |
| `0 9 1 * *` | 每月1号早上9点 |

**示例：**

```
你: 每天早上9点提醒我写日报
Agent: ✅ 定时任务已创建！计划：0 9 * * * — 每天早上9:00提醒你写日报
```

> **注意：** 提醒和定时任务目前存储在内存中，服务重启后会丢失。持久化存储将在后续版本中支持。

### 周期任务（Periodic Tasks）

周期任务是面向 UI 的定时 LLM 调用功能，用户可在「周期任务」页面直接创建和管理周期性任务，无需通过聊天指令。

#### 核心功能

- **任务创建** — 设置任务名称、Prompt 描述，指定执行模型和执行频次
- **模型选择** — 从已配置的 LLM Provider 中选择执行模型，按提供商分组展示
- **执行频次** — 支持三种频次模式：
  - **每小时** — 指定分钟，每小时执行一次
  - **每日** — 指定时:分，每天执行一次
  - **每月** — 指定日期、时:分，每月执行一次
- **执行结果** — 每个任务下方展示可折叠的执行结果列表，包含执行状态（成功/失败）、执行时间和输出内容

#### 使用方式

1. 点击左侧导航栏的「周期任务」进入页面
2. 点击「+ 添加新任务」展开创建表单
3. 填写任务名称、Prompt 描述
4. 从下拉列表中选择执行模型（按 LLM 提供商分组）
5. 选择执行频次（每小时/每日/每月），并设置具体时间
6. 点击「创建任务」完成任务创建
7. 任务列表中的每个任务都有「▶ 执行结果」按钮，点击可展开/折叠该任务的执行历史

#### 与聊天定时任务的区别

| 特性 | 周期任务（UI） | 定时任务（聊天） |
|------|---------------|----------------|
| 创建方式 | Web UI 表单 | 聊天中通过 Agent 工具 |
| 模型选择 | 每个任务可独立指定模型 | 使用当前聊天模型 |
| 执行结果 | UI 中可折叠展示 | 通过通知推送 |
| 适用场景 | 定期报告、数据分析等固定任务 | 临时性定时提醒 |

## 核心设计决策

1. **每用户独立 SQLite** — 每个用户拥有独立的数据库文件，使用 WAL 模式支持并发读取，杜绝跨用户数据泄露。

2. **Actor 模型** — 通过 tokio 任务 + mpsc 通道实现 UserActor 模式。无跨用户共享可变状态，零锁竞争，隔离干净。

3. **Provider 架构** — 记忆、LLM、上下文引擎均采用 trait-based provider 模式，可替换实现而无需修改核心逻辑。

4. **SSE 流式传输** — LLM 响应通过 SSE 经 HTTP 或 WebSocket 流式返回，工具调用与文本增量交替输出。

5. **技能自我改进** — Agent 从经验中创建技能并在使用中修补。

6. **记忆提示** — 定期提醒 Agent 将知识持久化为声明性事实。

7. **上下文压缩** — 当接近 token 上限时，压缩旧消息同时保护系统提示和最近上下文。

8. **静态二进制** — 单一二进制文件，无运行时依赖。

## 技术栈

| 层级 | 技术 |
|------|------|
| 语言 | Rust (edition 2024) |
| 异步运行时 | tokio |
| Web 框架 | axum |
| 数据库 | SQLite (sqlx, WAL 模式, FTS5) |
| 认证 | JWT (jsonwebtoken) + Argon2 |
| LLM 客户端 | reqwest + SSE 流式（5 个提供者） |
| 并发 | DashMap, mpsc channels |
| 前端 | React + Vite + TypeScript |
| 桌面应用 | Tauri v2（原生 macOS/Windows/Linux） |

## 许可证

Apache-2.0
