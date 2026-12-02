# Jcowork 微服务拆分建议文档

**日期**: 2026-12-02
**范围**: 对当前工程做全面盘点（16 个 Rust crate、2 个 Python 边车服务、React Web 前端、微信小程序、Tauri 桌面壳），并给出哪些能力可以独立成微服务的详细、分阶段建议。

---

## 1. 摘要

Jcowork 目前是一个**模块化良好的单体**：单个 `jcowork-server` 进程承载了 HTTP/WS 网关、每用户 Agent 运行时、全部后台任务（cron 执行器、RSI 调度器、摘要生成、回收站清理、飞书机器人监管），并与两个已经外部化的 Python 边车通信（Docling `:50060`、voice-lite `:50061`）。

Crate 边界足够清晰，拆分是可行的，但有两个特性约束着所有决策：

1. **每用户数据本地性** —— 状态存放在 SQLite 文件（`users.db`、共享 `jcowork.db`、每用户 `workspace_index.db`）以及每用户工作区目录中。任何被拆出的服务要么完全拥有自己的数据文件，要么接收 data-dir 句柄；不存在可以共享的网络数据库。
2. **双部署形态** —— 同一套后端被嵌入 Tauri 桌面应用（`jcowork-desktop`），桌面端会在本地自动拉起边车。每次拆分都必须保留**进程内 / localhost 回退路径**，确保桌面构建永远不需要服务网格。

**建议**：分三个波次拆分。

| 波次 | 服务 | 为什么先做 |
|------|------|-----------|
| 1（低风险、高收益） | **Web 搜索服务**、**文档智能服务**（合并 Docling + 索引）、**沙箱工具执行器** | 今天已经是进程边界形态（子进程/边车）；重负载或危险负载；与 Agent 循环零耦合 |
| 2（中等） | **异步 Agent Worker**（cron/RSI/摘要）、**语音实时网关**、**渠道网关**（飞书机器人） | 后台/长生命周期负载，具有不同的扩缩容与故障画像；需要任务队列或 WS 中继契约 |
| 3（仅在规模需要时） | **身份认证服务**、**LLM 代理** | 目前进程内运行良好；仅在多实例部署时才拆 |

**不要拆**：Agent 循环 / UserActor 核心、memory、skills，以及把 LLM router 变成强制网络一跳 —— 它们是产品延迟敏感的心脏，且与每用户状态紧耦合。

---

## 2. 现状盘点

### 2.1 Rust workspace（16 个 crate）

| Crate | 行数 | 职责 | 当前运行形态 |
|-------|-----|------|-------------|
| `jcowork-server` | 446 | 云端二进制：环境配置、启动引导、组装 `AppState`、拉起后台任务 | 进程入口 |
| `jcowork-gateway` | ~15,700（顶层 7,175 + router 8,515） | HTTP/WS 路由、JWT 鉴权、会话、聊天通道、语音通道、飞书机器人、cron 执行器、RSI、摘要、声纹、投递 | 进程内，单体主体 |
| `jcowork-agent` | 2,140 | Agent 循环（`loop.rs` 1,776）、Prompt 构建器、上下文引擎、委托 | 库，每用户轮次执行 |
| `jcowork-storage` | 8,733 | `workspace_index`（2,476）、`docling_manager`（1,133）、`excel_db`（995）、`user_store`（893）、`file_store`（793）、`doc_chunker`（580）、迁移、cron/rsi/feishu/settings 存储、`embedding_client`（252）、`vector_index`（220） | 基于 SQLite 文件的库 |
| `jcowork-tools` | 4,659 | 工具注册表 + 工具：excel_db、file_ops、public_docs、doc_retrieve、bing_search（441）、shell（246）、doc_search、cron、pdf_parse、memory、skill、todo | 库；部分工具会拉起子进程 |
| `jcowork-connectors` | 2,283 | 用户自管 API/MCP 集成；MCP 客户端（stdio 子进程 + streamable HTTP）、API 执行器 | 库；会拉起子进程 |
| `jcowork-voice` | 1,620 | 语音配置、VAD 分段、云端（Qwen Omni duplex）+ 本地 ASR/TTS 客户端、会话状态 | 库，供网关语音通道使用 |
| `jcowork-cron` | 1,153 | Cron 调度器、SQLite 持久化任务恢复、提醒广播 | 进程内后台任务 |
| `jcowork-feishu` | 1,175 | 飞书客户端、事件加解密、`lark_cli` 运行器（552） | 库；监管外部 CLI |
| `jcowork-llm` | 1,279 | Provider trait、OpenAI 兼容 SSE 客户端、多供应商路由（`providers.json`） | 库，共享 `Arc<RwLock<LlmRouter>>` |
| `jcowork-skills` | 1,420 | 技能管理器、内置技能、GitHub 导入 | 基于共享 `jcowork.db` 的库 |
| `jcowork-memory` | 516 | Memory provider trait + SQLite/FTS5 内置实现 | 基于共享 `jcowork.db` 的库 |
| `jcowork-logs` | 477 | 结构化 JSONL 日志写入（LLM 请求、工具结果） | 库，按 data-dir 写文件 |
| `jcowork-sms` | 505 | 阿里云短信 + dev provider，每日限额 | 库 |
| `jcowork-mail` | 505 | SMTP（lettre）+ dev provider，每日限额 | 库 |
| `jcowork-desktop` | 633 | Tauri v2 壳，嵌入同一套网关；自动启动边车 | 桌面进程 |

### 2.2 已有外部服务（已具备微服务形态）

| 服务 | 端口 | 端点 | 消费方 |
|------|------|------|--------|
| `services/docling`（FastAPI，已有 Dockerfile） | 50060 | `GET /health`、`POST /convert`（PDF/Word/PPT → Markdown）、`POST /embed`（sentence-transformers）、`GET /assets/{hash}/{file}` | `embedding_client.rs`、`workspace_index.rs`、`pdf_parse` 工具；生命周期由 `docling_manager.rs` 管理（桌面端自动启动） |
| `services/voice-lite`（FastAPI） | 50061 | `GET /health`、`POST /embed`（声纹）、`WS /asr`（Qwen3-ASR MLX / sherpa 回退）、`WS /tts`（kokoro / melo） | `jcowork-voice` 本地后端；云端 DashScope 回退 |
| `scripts/web_search.py`（Playwright） | — | **不是服务**：每次搜索由 `bing_search.rs` 作为一次性子进程拉起（搜狗 WAP 优先，cn.bing.com 回退） | `web_search` 工具 |

### 2.3 数据归属地图

| 存储 | 位置 | 当前归属 | 备注 |
|------|------|----------|------|
| 账号 | `{data_dir}/users.db` | `UserStore` | 全局，已与用户数据分离 |
| 共享应用库 | `{data_dir}/jcowork.db` | memory、skills、cron 任务、用户/应用设置、飞书配置、connectors | 行级按 `user_id` 隔离 |
| 文档索引 | `{data_dir}/{user_id}/workspace_index.db` | `WorkspaceIndex` | 每用户 FTS5 + 向量分块 |
| 工作区文件 | `{data_dir}/{user_id}/…` | `FileStore`、shell/file 工具 | 每用户沙箱根目录 |
| 声纹 | `{data_dir}/{user_id}/voiceprint.json` | voiceprint 模块 | 每用户 |
| 供应商配置 | `{data_dir}/providers.json` | `LlmRouter` | 部署级，UI 可管理 |
| 日志 | `{data_dir}/logs/*.jsonl` | `LogWriter` | 结构化 LLM/工具审计 |

### 2.4 进程内后台任务（拆分候选）

- `cron_executor::spawn_cron_executor` —— 独立于 WS 连接执行周期性 Agent 轮次；另有 `spawn_trash_purger`。
- `rsi::RsiService::spawn_scheduler` —— 每日选择性开启的自我分析（admin 范围会读取*所有*账号的用量）。
- `summary::SummaryService` —— fire-and-forget 的 LLM  feed 摘要 + 同步的文档详情长摘要。
- `feishu_bot::FeishuBotManager` —— 为每个开启技能的账号监管一个 `lark-cli event consume` 子进程，负责重连并执行 Agent 轮次。
- `voice.rs` 通道 —— WS PCM 中继、VAD、语义门控、打断（barge-in）、TTS 流式回传。

### 2.5 耦合热点

- `AppState` 有 **24 个字段**，且在**三处**构造（`jcowork-server/main.rs`、`jcowork-desktop/main.rs`、`gateway/tests/api_integration.rs`）。每次拆分都要同时改这三处。
- 网关 router 把鉴权/公开路由与约 60 条认证路由混在一个文件里；通道处理器（`ws.rs`、`voice.rs`、`feishu_bot.rs`）通过 `SessionManager` 共享 `TaskSink`/`RunningTask` 语义。
- 工具直接访问存储（`WorkspaceIndex`、`FileStore`）和共享 SQLite 连接池 —— 目前还没有可以下刀的数据访问边界。

---

## 3. 拆分评判标准

一个能力适合拆成微服务，当且仅当它在以下维度得分较高：

1. **已有进程边界** —— 今天已经是子进程/边车（切割成本最低）。
2. **独特的资源画像** —— CPU/GPU 密集、浏览器密集或长连接，不应与聊天延迟争抢资源。
3. **爆炸半径隔离** —— 崩溃/挂起（浏览器、CLI、用户代码）绝不能拖垮网关。
4. **清晰的数据归属** —— 完全拥有自己的文件/表，或者无状态。
5. **独立扩缩容** —— 负载增长轴与交互式聊天不同。
6. **可容忍的延迟预算** —— 不在亚 100ms 交互路径上（或可以同机部署）。

反向标准：与 `UserActor` 轮次语义紧耦合、共享可变内存状态（`DashMap` 会话、运行中任务注册表）、或被多个模块访问的每用户 SQLite。

---

## 4. 第一波 —— 低风险、高收益拆分

### 4.1 Web 搜索服务（`jcowork-search`）

**现状**：`bing_search.rs`（441 行）解析 `~/.jcowork/venv/bin/python` 路径，**每次搜索调用**都拉起一次 `scripts/web_search.py`（378 行，Playwright，搜狗 WAP → Bing 回退）。每次调用都要付出浏览器冷启动成本；反爬状态（cookie、会话）用完即弃；浏览器挂起只能靠子进程超时兜底；`crates/jcowork-desktop/web_search.py` 这份重复拷贝还必须保持同步。

**目标**：一个常驻的 FastAPI/Playwright 服务（与 docling/voice-lite 同一模式），端口例如 `50062`。

```
POST /search        {query, num_results, engine?} → {results: [{title,url,snippet}], engine_used}
GET  /health        → {browser_ready, engines: [...]}
POST /fetch         {url} → {text, html?}        # 可选：吸收 fetch_url 路由逻辑
```

**为什么适合**：无状态 HTTP 契约；浏览器池摊薄启动成本（预计多秒级 → 亚秒级热搜索）；持久化 cookie jar 提升搜狗/Bing 反爬存活率；浏览器崩溃被隔离；Python venv/Playwright 依赖彻底离开 Rust 构建/部署路径。

**迁移步骤**：
1. 把 `web_search.py` 逻辑包装成 `services/search/` 下的 FastAPI 应用；维护热浏览器上下文池（1–2 个上下文，失败即回收）。
2. 在 `jcowork-tools` 中新增 `SearchClient`，提供两种实现：HTTP（服务器模式）与现有子进程路径（桌面回退），通过环境变量（`JCWORK_SEARCH_URL`）选择。
3. 仿照 voice-lite 增加 `make setup-search` / `make search` 目标；补一个 Dockerfile。
4. 桌面端也指向 localhost 服务后（用类似 `DoclingManager` 的管理器自动启动），删除重复的脚本拷贝。

**风险**：持久会话下反爬行为可能不同 —— 保留按次子进程路径作为回退。常驻浏览器内存占用（约 300–500 MB）—— 服务器上可接受，桌面端做成懒启动。

**工作量**：约 2–3 天。**优先级**：P0 —— 全仓库性价比最高的一项。

### 4.2 文档智能服务（`jcowork-docs`）

**现状**：仓库中最大的内聚块 ——
storage 中的 `workspace_index.rs`（2,476）+ `doc_chunker.rs`（580）+ `vector_index.rs`（220）+ `embedding_client.rs`（252）+ `docling_manager.rs`（1,133）；`doc_index.rs` 路由（756）；`pdf_parse` / `doc_retrieve` / `doc_search` 工具（约 886）；再加上已有的 Docling 边车（487 行 Python）。索引流程（解析 → 分块 → 向量化 → 写 FTS/向量）跑在网关进程内，与聊天争抢 CPU；而 embedding 本来就已经跨 HTTP 边界。

**目标**：把 Rust 索引流水线与 Python Docling 服务合并成**一个文档服务**，由它拥有每用户的 `workspace_index.db` 文件：

```
POST /index           {user_id, workspace_root, path?} → 任务 id（异步重建索引）
GET  /search          ?user_id&q&limit               → FTS 命中
GET  /search/vector   ?user_id&q&limit               → 语义命中
GET  /content         ?user_id&path                  → 已索引的 markdown/分块
PUT  /content         …                              → 更新并失效摘要缓存
POST /convert         （保留现有 Docling 端点）
POST /embed           （保留）
GET  /assets/…        （保留）
GET  /health
```

**为什么适合**：产品中最重的 CPU 负载（PDF 解析、向量化）；数据完全自有（每用户索引库 + 资产缓存）；网关本来就有一半流量走 HTTP；后续可自然纳入 OCR、Excel 解析（`excel_db`，995 + 769 行）。

**迁移步骤**：
1. 阶段 A（低成本）：只把*索引流水线*（解析/分块/向量化编排）移到现有 Docling 服务的任务 API 后面；搜索读取仍留在 Rust 侧、直接读同一批 SQLite 文件（单写者纪律：写入只经由服务）。
2. 阶段 B：把 FTS/向量读取端点也移入服务；`doc_retrieve`/`doc_search` 工具与 `doc_index` 路由变成薄 HTTP 客户端。
3. 在 `jcowork-storage` 中引入 `DocService` trait，提供 `Local`（现有代码）与 `Remote` 两种实现，桌面端保持阶段 A 行为。

**风险**：跨进程 SQLite 单写者问题 —— 必须把*所有*索引写入路由到该服务（已使用 WAL 模式）。feed/公开文档路由会读索引数据，必须走同一个客户端。这是第一波中工作量最大的一项，放在搜索之后做。

**工作量**：阶段 A 约 1 周；阶段 B 约 1–2 周。**优先级**：P1。

### 4.3 沙箱工具执行器（`jcowork-runner`）

**现状**：`shell.rs` 执行用户/Agent 命令，所谓"沙箱"只有工作区 cwd + 超时；`file_ops.rs`（701）写文件；MCP stdio connector 拉起任意子进程（`mcp_client.rs`）；`code_engineer` 技能对这些工具做门控。这一切都跑在**网关进程的操作系统上下文里** —— 一条恶意或有 bug 的命令就能读到服务器环境变量（API key！）、其他用户的数据目录，甚至杀掉进程。

**目标**：一个执行服务，成为*唯一*运行不可信代码的地方，以容器部署（或至少在 macOS 上用独立 OS 用户 / sandbox-exec 配置）：

```
POST /exec            {user_id, workspace_root, cmd, timeout} → {stdout, stderr, exit}
POST /mcp/call        {connector_id, tool, args}              → 工具结果
GET  /health
```

网关保留 `Tool` trait；`ShellTool` 与 MCP-stdio 执行器变成 gRPC/HTTP 客户端。执行器每次请求只挂载 `{data_dir}/{user_id}`；无法访问 `users.db`、`providers.json`、`.env` 或其他用户目录。

**为什么适合**：这更多是一次**安全**拆分而非扩缩容拆分 —— 把"路径约定 + 技能门控"变成真正的隔离边界。同时隔离失控用户代码导致的崩溃/OOM。

**迁移步骤**：
1. 定义执行契约（stdout 流式可选；先做带超时的缓冲式）。
2. Docker 镜像按用户读写挂载工作区卷；seccomp/no-new-privileges；CPU/内存限额。
3. 桌面回退：保留进程内执行（本地单用户机器，威胁模型不同），藏在同一个 trait 后面。

**风险**：需要长会话的 MCP stdio 服务器（initialize 握手）—— 在执行器内部维护按 connector 的子进程注册表，而不是按次拉起。延迟：localhost HTTP 增加约 1ms，相对命令执行时间可忽略。

**工作量**：约 1 周。**优先级**：P1（若多租户云部署在即，则 P0）。

---

## 5. 第二波 —— 后台与渠道服务

### 5.1 异步 Agent Worker（`jcowork-worker`）

**现状**：三类 fire-and-forget/批处理负载共享网关进程：
- `cron_executor.rs`（703）—— 周期性 Agent 轮次 + 回收站清理，
- `rsi.rs`（1,320）—— 每日自我分析（admin 范围聚合所有账号），
- `summary.rs`（845）—— feed 摘要与文档详情摘要。

它们都直接调用 `agent_loop::run_turn` / `LlmRouter`，因此是**库耦合而非状态耦合**：其持久化状态（cron 结果、`rsi_reports`、摘要缓存）存放在它们可以完全拥有的 SQLite 表中。

**目标**：一个复用现有 crate 的 worker 二进制（`jcowork-agent`、`jcowork-llm`、`jcowork-storage` 本来就是库），加一个轻量任务队列。鉴于整个技术栈以 SQLite 为中心，**先不要引入 Kafka/RabbitMQ** —— `jcowork.db` 里一张 `jobs` 表配合抢占式认领（或已有 Redis 时用 Redis list）就足够了：

```
网关    ──enqueue(job)──►  jobs 表 / 队列  ──claim──►  worker 池
worker  ──写结果──► cron_results / rsi_reports / summaries（表结构不变）
网关    ──读结果──► feed / cron / rsi 路由（不变）
```

**为什么适合**：批量 LLM 调用耗时长（分钟级）、突发（凌晨 3 点 RSI、cron 整点触发）、可重试 —— 与交互式聊天完全相反。Worker 可以独立扩缩/暂停/重启而不影响在线会话；worker OOM 不再杀死聊天。

**关键设计决策**：
- cron *调度器*（计时、广播）留在网关；只有*执行*搬走。"立即运行" API 改为入队而非直接 spawn。
- 必须保留 cron 运行的运行中任务/停止语义：worker 通过一个小型回调 API 注册运行状态，或由网关轮询任务状态（当前 UI 本来就轮询结果）。
- 摘要生成对延迟不敏感（feed 失败重试是既有设计）—— 是第一个迁移的理想任务类型。

**迁移顺序**：摘要任务 → RSI 运行 → cron 执行。每一步都保留进程内路径并置于 feature flag 之后，供桌面端使用。

**工作量**：约 2 周。**优先级**：P2（当日活用户让凌晨突发变得可感知时升为 P1）。

### 5.2 语音实时网关（`jcowork-voice-gw`）

**现状**：`gateway/voice.rs`（1,164）+ `jcowork-voice`（1,620）+ `voiceprint.rs`（196）+ `admin_voice`/`voiceprint_api` 路由（约 466）。网关中继二进制 PCM WS 帧、运行 VAD/语义门控、管理云端 duplex 会话与本地边车会话，并把 TTS 流式回传。voice-lite（`:50061`）已经把 ASR/TTS 外部化。

**目标**：一个专用 WS 服务，拥有完整的实时会话（麦克风帧进，`tts_audio`/文本增量出）。它通过其他渠道共用的内部轮次 API（见 5.3）调用**核心 Agent**，并调用 voice-lite 边车完成本地语音处理。

**为什么适合**：长生命周期、延迟敏感的连接，扩缩容轴完全不同（并发通话数，而非 RPS）；音频中继流量不应流经主网关；语音会话崩溃被隔离。

**阻塞项 / 前置条件**：Agent 轮次目前走进程内 `TaskSink` + `SessionManager`。拆分要求核心暴露一个**内部轮次 API**（HTTP/SSE 或 WS：`POST /internal/turns` 流式事件，`POST /internal/turns/{id}/stop`）。这是*所有*渠道拆分中最有价值的一次重构 —— 做一次，处处复用。

**工作量**：内部轮次 API 就绪后约 2 周。**优先级**：P2；语音用量成规模前保持进程内。

### 5.3 渠道网关（`jcowork-channels`）

**现状**：`feishu_bot.rs`（622）为每个开启的账号监管一个 `lark-cli event consume` 子进程（NDJSON 解析、重连、去重），另有 `feishu.rs` webhook 处理器（321）与 `jcowork-feishu` crate（1,175）。小程序与 Web 聊天走主 WS。

**目标**：一个渠道服务，拥有全部第三方 IM 连接（今天是飞书；后续按既有渠道扩展模板接入 Slack/钉钉/微信）。它把入站事件归一化后调用核心的内部轮次 API；回复由服务直接通过渠道 IM API 发出。

**为什么适合**：子进程监管正是那种易出错、长生命周期的 I/O，值得独立进程；渠道断连/重连风暴不再影响网关；新渠道可独立部署。每用户飞书配置随之迁移（自有 `feishu_configs` 表，或经核心 API 读取）。

**迁移步骤**：(1) 内部轮次 API（与 5.2 共享）；(2) 把 `FeishuBotManager` + `lark_cli` 移入新二进制 crate `jcowork-channels`，复用 `jcowork-feishu`；(3) 网关只保留配置 CRUD 路由，代理到该服务；(4) 桌面端保留进程内管理器。

**工作量**：轮次 API 就绪后约 1–2 周。**优先级**：P2。

---

## 6. 第三波 —— 仅在规模需要时拆分

### 6.1 身份认证服务（`jcowork-identity`）

**范围**：`auth.rs`（421）、`user_store.rs`（893）、`jcowork-sms`（505）、`jcowork-mail`（505）、验证码（179）、路由 `auth_api`/`email_api`/`profile`/`public_users`/`admin_users`/`admin_mail`（约 2,100）。

**评估**：隔离度已经很好 —— `users.db` 是独立数据库，JWT 无状态，短信/邮件有 provider trait 和每日限额。拆分很直接（拥有 `users.db`，暴露登录/注册/验证/用户管理 API；其他服务用共享密钥本地验证 JWT）。**但**在当前规模下收益有限：鉴权流量低，登录延迟反而多一跳。触发条件：多个网关实例需要共享账号状态，或合规要求隔离 PII/凭据。

**工作量**：约 1–2 周。**优先级**：P3。

### 6.2 LLM 代理（`jcowork-llm-proxy`）

**范围**：`jcowork-llm`（1,279）+ `providers.json` 管理 + 用量计量（目前在 `jcowork-logs`）。

**评估**：在供应商前面放一个 OpenAI 兼容代理可以集中管理 API key（各服务环境里不再有 key）、限流、重试与 token 计费。但流式 SSE 透传会在*最延迟敏感的路径*上多一跳，而 router 本来就是一个干净的共享库。建议仅当多个服务（worker、voice-gw、channels）各自需要供应商访问、key 散落成为真实运维问题时再做。即便那时，也优先用配置同步分发 `providers.json`，而不是强制代理一跳。

**优先级**：P3 / 可选。

### 6.3 可观测性

`jcowork-logs`（477）应当**保持为库**。结构化 JSONL 已是正确格式；用 Vector/Promtail 把文件采集到 Loki/ClickHouse，而不是自建日志微服务。第一波落地后，补充贯穿网关 → 各拆出服务的 trace ID。

---

## 7. 不要拆的部分

| 模块 | 原因 |
|------|------|
| `jcowork-agent` 循环 / UserActor / `SessionManager` | 交互式心脏；亚秒级轮次延迟；跨渠道在内存中共享 `RunningTask`/停止语义。拆出去会让每个聊天 token 都变成网络一跳。它应当成为其他服务调用的**核心服务**，而不是被别人包一层的服务。 |
| `jcowork-memory`、`jcowork-skills` | 很小（516 / 1,420 行），每轮都要读，行在共享 `jcowork.db` 中。每轮为查记忆多一次网络跳是纯成本。 |
| `jcowork-cron` 调度器（计时部分） | 1,153 行，进程内广播简单且正确；只有*执行*搬走（见 5.1）。 |
| `excel_db` 查询引擎 | 读取由上传文件派生的每用户 SQLite；若要归属，应随文档服务（4.2），不应独立。 |
| Web 前端 / 小程序 | 本来就是独立部署物；除代理/base-URL 配置外不受影响。 |

---

## 8. 横切设计规则

1. **每次拆分都要有双形态契约**：定义 trait（如 `SearchBackend`、`DocService`、`ExecBackend`），提供 `Local`（今天的代码）与 `Remote`（HTTP）两种实现。服务器模式经环境变量选择（`JCWORK_SEARCH_URL`、`JCWORK_DOCS_URL` 等）；桌面端默认 `Local` 或 localhost 自动启动（复用 `DoclingManager` 模式）。这保证三处 `AppState` 构造点全部可用。
2. **内部轮次 API 先行**：任何渠道/worker 拆分之前，先暴露 `POST /internal/turns`（SSE 流式 Agent 事件）+ stop，用服务令牌鉴权。`ws.rs`、`voice.rs`、`feishu_bot.rs`、`cron_executor.rs` 已经收敛到 `agent_loop::run_turn` + `TaskSink` —— 把这个接缝正式化。
3. **数据归属**：一个 SQLite 文件只能有一个写入服务。过渡期读取可以保持直连（共享卷上的文件），但写入必须路由到归属方。禁止跨服务 SQL。
4. **鉴权**：面向用户的服务用共享密钥本地验证现有 JWT；服务间调用使用静态内部令牌 + 网络策略。绝不把用户 JWT 转发给沙箱执行器。
5. **部署**：扩展现有 `docker compose` 配置（Makefile 已有 `docker-up`），按 profile 组织 compose 文件：`core`（网关 + web）、`wave1`（search、docs、runner）、`wave2`（workers、channels、voice-gw）。桌面端完全无视这些。
6. **前端零改动**：所有 `/api/*` 路由留在网关；拆出的服务永远不直接暴露给浏览器（避免 CORS、Vite 代理顺序问题与鉴权面扩大）。由网关代理或聚合。
7. **可观测性**：在每次服务调用中传播 request/turn ID 头；执行器与搜索客户端保持结构化 `ok/error_kind` 工具结果日志约定。
8. **契约测试**：每个服务配一个冒烟测试（类似 `scripts/smoke_mp_client.js`），在 CI 中针对 compose profile 运行；网关集成测试（`api_integration.rs`）在 local 与 remote 两种模式下各跑一遍。

---

## 9. 路线图与工作量汇总

| 阶段 | 交付物 | 工作量（估） | 启动时机 |
|------|--------|--------------|----------|
| 0 | 内部轮次 API 接缝 + 服务客户端 trait 模式 + compose profile | 约 1 周 | 立即（为一切铺路） |
| 1a | Web 搜索服务（4.1） | 2–3 天 | 现在 —— 今天每次搜索都在付冷启动成本 |
| 1b | 沙箱工具执行器（4.3） | 约 1 周 | 任何不可信多租户云部署之前 |
| 1c | 文档服务阶段 A：异步索引（4.2） | 约 1 周 | 索引明显与聊天争抢 CPU 时 |
| 1d | 文档服务阶段 B：搜索读取迁移 | 1–2 周 | 1c 稳定之后 |
| 2a | 异步 worker：摘要 → RSI → cron（5.1） | 约 2 周 | 后台突发影响聊天延迟时 |
| 2b | 渠道网关：飞书（5.3） | 1–2 周 | 接入第二个 IM 渠道时 |
| 2c | 语音实时网关（5.2） | 约 2 周 | 并发通话量增长时 |
| 3 | 身份认证（6.1）、LLM 代理（6.2） | 各 1–2 周 | 仅多实例部署 / 合规需要时 |

**第一波合计**：约 3–4 周，交付三个价值最高的边界（搜索延迟、安全隔离、CPU 隔离），前端零改动，桌面端完全兼容。

---

## 10. 决策矩阵（一览）

| 候选 | 当前形态 | 耦合度 | 状态归属 | 扩缩容驱动 | 结论 |
|------|----------|--------|----------|------------|------|
| Web 搜索 | 按次 Python 子进程 | 低 | 无状态 | 浏览器内存、热会话 | **拆（P0）** |
| 文档索引 + Docling | 进程内 + HTTP 边车 | 中 | 自有每用户索引库 | CPU（解析/向量化） | **拆（P1）** |
| Shell / MCP-stdio 执行 | 进程内子进程拉起 | 低 | 无状态（工作区挂载） | 安全隔离 | **拆（P1）** |
| 摘要 / RSI / cron 执行 | 进程内后台任务 | 中（Agent 库） | 自有结果表 | 批量 LLM 突发 | **拆（P2）** |
| 飞书机器人连接 | CLI 子进程监管 | 中 | 飞书配置 | 长连接 | **拆（P2）** |
| 语音实时通道 | 进程内 WS 中继 | 中高 | 声纹文件、会话 | 并发通话 | **拆（P2，轮次 API 之后）** |
| 身份 / 账号 | 进程内、独立数据库 | 低 | `users.db` | 仅多实例 | 暂缓（P3） |
| LLM 路由 | 共享库 | 高（每轮） | `providers.json` | 仅 key 管理 | 暂缓（P3） |
| Agent 循环 / memory / skills / 会话 | 进程内核心 | 极高 | 共享 + 每用户库 | — | **留在核心** |
| 日志 | 库（JSONL） | 低 | 日志文件 | — | 保留；采集到收集器 |