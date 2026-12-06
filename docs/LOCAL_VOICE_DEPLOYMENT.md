# 全双工语音本地化部署方案（开源模型替代 DashScope 云端 ASR/TTS）

> 状态：**方案 B 已实施**（本地 sherpa-onnx sidecar + 云端/本地开关 + 云端不可用自动回退）；方案 A（GPU 档）仍为规划。
> 目标：用可本地部署的开源模型替换当前云端 `qwen3.8-omni-flash-realtime`（流式 ASR）与
> `qwen-audio-3.1-tts-plus`（流式 TTS），**保留现有全双工体验**：server-VAD 打断（barge-in）、
> 流式转写气泡、双路输出（聊天详情 + 简洁口语播报）、`voice_stage` 落盘归因。
> 范围：只替换「语音 ↔ 文本」两端；中间的 agent 工具循环、播报改写轮（spoken_summary）不动。
>
> **已落地（方案 B）**：
> - 后端开关：Settings 语音卡片「语音后端：云端 / 本地」（`VoiceConfig.backend`，热切换）；
> - 自动回退：选云端时，ASR/TTS 连接失败或会话中断 → 自动改连本地 sidecar，落盘 `backend_fallback`；
> - sidecar：`services/voice-lite/app.py`（sherpa-onnx 2.0.3，纯 CPU，端口 50061，/asr + /tts + /health）；
> - 安装/启动：`make setup-voice-lite` / `make voice-lite`（或 scripts/setup-voice-lite.sh / start-voice-lite.sh）；
> - Rust 侧：`jcowork-voice::{LocalAsrClient, LocalTtsClient, AsrSession, TtsSession}`，gateway 编排零改动复用。

---

## 1. 现状与替换点

当前链路（详见 `voice_flow_analysis.tmp.md`）：

```
浏览器麦克风 PCM 16k ──WS──▶ gateway /api/voice
   ├─ M3 OmniAsrClient ──wss──▶ DashScope Omni realtime（云端 ASR，server_vad）
   ├─ M4-M7 agent_loop（工具循环，云端/任意 LLM）──▶ 聊天详情
   ├─ M11 spoken_summary 播报改写（同 LLM）
   └─ M8-M9 SpeechSegmenter → TtsClient ──wss──▶ DashScope 原生双工 TTS（云端）
                                        ◀──binary PCM 24k── tts_audio → 浏览器
```

需要替换的只有两个 WS 客户端，且它们的事件接口已经是稳定契约：

| 模块 | 文件 | 事件契约（保持不变） |
|---|---|---|
| ASR 客户端 | `crates/jcowork-voice/src/omni_asr.rs` | `AsrEvent::{Ready, SpeechStarted, SpeechStopped, TranscriptDelta{text,stash}, TranscriptCompleted{transcript}, Error, Closed}` |
| TTS 客户端 | `crates/jcowork-voice/src/tts.rs` | `TtsEvent::{AudioDelta(Vec<u8> /*24k s16le mono*/), ResponseDone, Error, Closed}` |
| 编排 | `crates/jcowork-gateway/src/voice.rs` | barge-in / 双路输出 / 分句 / 日志，全部复用 |
| 配置 | `crates/jcowork-voice/src/config.rs` | `VoiceConfig`（app_settings key `voice`，Settings 页管理，热切换） |

**结论：gateway 编排层零改动或近零改动；新增两个本地客户端 + 配置后端开关即可。**

---

## 2. 开源模型选型

### 2.1 流式 ASR（替代 Omni realtime 的转写 + server_vad 部分）

| 候选 | 流式 | 中文效果 | 资源 | 许可 | 评价 |
|---|---|---|---|---|---|
| **Qwen3-ASR-1.7B（5-bit MLX，mlx-audio）** | ⚠️ 整句识别（silero-VAD 切段 + 增长缓冲节流重译出 partial） | 一线水平，多语种（中/粤/英/日/韩等 11 语） | Apple Silicon Metal 加速，5-bit 权重 ~1.2GB | Apache-2.0 | **主推（方案 B，Apple Silicon）**：LLM 级 ASR，中文与中英混读均强；非 Apple 平台自动回退 sherpa |
| **FunASR Paraformer-zh-streaming**（+FSMN-VAD +CT-Transformer 标点） | ✅ 真流式（chunk 约 600ms 可调） | 中文一线水平，带标点/ITN | CPU 可跑（RTF<0.5），GPU 更佳；官方提供 runtime SDK 与 WebSocket 服务 | 代码 MIT；模型 ModelScope 许可（可商用，发布前核对模型卡） | **主推（方案 A）**：中文、流式、VAD、标点一条龙，与现有「partial 前缀+后缀」语义最接近 |
| **sherpa-onnx streaming paraformer（zh-en 双语，FunASR 导出）** | ✅ 真流式 | 中文一线水平（实测整句零错字） | 纯 CPU、RTF≈0.03，fp32 内存 ~1GB | Apache-2.0 | **方案 B 兜底（非 Apple Silicon / MLX 模型缺失）**：中文准确率显著优于 zipformer；int8 与 fp32 精度接近，但为稳妥用 fp32 |
| sherpa-onnx streaming zipformer（zh-en 双语，2023-02-20） | ✅ 真流式（chunk 320ms 级） | 一般：同音错字多；**int8 量化会出现重复字（"大大大模型型"）** | 纯 CPU、内存 <1GB | Apache-2.0 | 降级备选：仅当 paraformer 模型缺失时启用，且必须 fp32（int8 重复字不可接受） |
| SenseVoice-Small + silero-VAD 切段 | ⚠️ 伪流式（VAD 切段后整段识别） | 很好，多语种 | CPU 快 | 模型许可需核对 | 备选：实现简单，但 partial 体验差（无逐字上屏），只在整句结束时出文本 |
| faster-whisper / whisper.cpp | ❌ 滑窗伪流式 | 中文一般、易幻觉 | GPU 才实用 | MIT | 不推荐：延迟与幻觉都不适合对话场景 |

VAD 统一说明：云端 Omni 的 `server_vad`（SpeechStarted 触发 barge-in）在本地由
**FSMN-VAD（方案 A）或 silero-VAD（方案 B）** 承担，在 sidecar 内做，网关侧协议不变。

### 2.2 流式 TTS（替代 Qwen-Audio-TTS-Plus）

| 候选 | 流式首包 | 音质/自然度 | 资源 | 许可 | 评价 |
|---|---|---|---|---|---|
| **Qwen3-TTS-12Hz-1.7B-CustomVoice（8-bit MLX，mlx-audio）** | 句子级合成，Apple Silicon 实测 WS 首包 1.1–2.2s（随句长） | 中文对话级自然度，预置说话人（Vivian/Serena/Uncle_Fu/Dylan 等），中英混读 | Apple Silicon Metal，RTF≈0.47，权重 ~3GB | Apache-2.0 | **主推（方案 B，Apple Silicon）**：ASR 回环 19/20（唯一 miss 为英文缩写偶发误识，重试 3/3 通过），归一后 RMS std=0；Qwen3-TTS 缺失/加载失败回退 Kokoro，非 Apple 平台回退 melo |
| **Kokoro-82M-v1.1-zh（MLX，mlx-audio）** | 句子级合成，Apple Silicon 实测首包 52–456ms | 中文对话级自然度，100 个中文音色（zf_*/zm_*），显著优于 VITS 播音腔 | Apple Silicon Metal 加速，RTF≈0.04，权重 ~350MB | Apache-2.0 | **Apple Silicon 兜底（Qwen3-TTS 缺失/加载失败）**：需 misaki[zh] 1.1 前端（注音符号分词）；非 Apple 平台自动回退 melo |
| **CosyVoice2-0.5B**（FunAudioLLM） | 官方标称 ~150ms（GPU，收 5 字即合成） | 中文对话级第一梯队，支持零样本音色克隆、语速控制 | GPU 建议 ≥6GB 显存；CPU 可跑但首包秒级 | Apache-2.0（代码+权重） | **主推（方案 A）**：与云端体验最接近，克隆 3–10s 参考音频即可复刻 `longanlingxin` 类音色 |
| **sherpa-onnx vits-melo-tts-zh_en / matcha-icefall-zh-baker** | 纯 CPU 即近实时（整句合成后分块下发） | 清晰自然，但「播音腔」，韵律逊于 CosyVoice2/Kokoro；逐句响度漂移大（实测 8.75×），需归一 | 纯 CPU，内存 <1GB，Mac/Win/Linux | Apache-2.0 / MIT | **方案 B 兜底（非 Apple Silicon / MLX 模型缺失）**：零 GPU 依赖，句子级流式 |
| Fish-Speech / OpenAudio S1 | 流式支持 | 很好，克隆强 | GPU | ⚠️ 权重非商用许可（CC-BY-NC-SA 系），商用需授权 | 备选（仅内部/非商用） |
| GPT-SoVITS v2/v3 | 流式支持，首包 ~500ms | 少样本克隆音色最像 | GPU，微调门槛高 | MIT | 备选：需要固定专属音色且愿意微调时 |
| IndexTTS2 | 支持 | 很好，情感可控 | GPU | 核对模型卡 | 备选 |
| ChatTTS | 流式 | 对话感强但稳定性一般 | GPU 小 | ⚠️ 权重非商用 | 不推荐主用 |

### 2.3 端到端全双工 Omni 模型（为什么不作为主路线）

MiniCPM-o 4.5（9B，llama.cpp 量化后 12GB 显存 RTX 5070 全双工 RTF≈0.4）、GLM-4-Voice、
Qwen2.5-Omni-7B 等开源全模态模型可以「边听边说」，但它们**自带 LLM，会绕过 jcowork 的
agent 工具循环、技能、记忆与播报改写**——这正是本产品的核心价值。因此：

- 主路线保持 **ASR → agent_loop → 改写 → TTS** 的分离式管线，只换两端模型；
- Omni 模型仅作为未来「纯闲聊模式」的可选项，不在本方案范围。

---

## 3. 部署拓扑（两档，可按机器自动降级）

### 方案 A：有 GPU 的 Linux 服务器（体验对齐云端）

```
jcowork gateway (Rust)
  ├─ WS ws://127.0.0.1:50061/asr   → voice-asr sidecar（FunASR runtime：
  │                                   paraformer-zh-streaming + fsmn-vad + 标点）
  └─ WS ws://127.0.0.1:50062/tts   → voice-tts sidecar（CosyVoice2-0.5B，
                                      FastAPI/WS 包装，流式 yield PCM 24k）
```

- 两个 sidecar 沿用 `services/docling` 的既有模式：`services/voice-asr/`、`services/voice-tts/`
  各含 `app.py + requirements.txt（锁版本）+ Dockerfile`，配套 `scripts/setup-voice.sh/.ps1`。
- 模型权重从 ModelScope 下载（国内快），缓存到 `JCWORK_DATA_DIR/models/`，首次启动自动拉取。
- docker compose 增加两个服务（GPU 直通 `deploy.resources.reservations.devices`），
  与现有 docling 服务并列；无 GPU 时 compose profile 切方案 B。

### 方案 B：纯 CPU / macOS（MacBook Air 等端侧，零 GPU）

```
jcowork gateway (Rust)
  └─ WS ws://127.0.0.1:50061/voice → voice-lite sidecar（单进程：
        Apple Silicon：Qwen3-ASR-1.7B-5bit（MLX）整句 ASR + silero-VAD 切段/barge-in；
        其他平台：streaming paraformer zh-en ASR（fp32，zipformer fp32 备选）；
        Apple Silicon：Qwen3-TTS-12Hz-1.7B-CustomVoice（8-bit MLX）TTS（Kokoro-82M-v1.1-zh 兜底）；其他平台：vits-melo-tts-zh_en；
        所有 TTS 输出逐句响度归一，播报音量恒定）
```

- 单个 Python sidecar，同一端口两条 WS 路由；Apple Silicon 上 ASR 走 MLX（Metal），
  其余平台 sherpa-onnx（ONNX Runtime CPU）；内存合计约 2–2.5GB，Apple Silicon 实测可实时。
- TTS 为句子级合成：现有 `SpeechSegmenter` 已按句喂入，sidecar 合成一句立即分块回传，
  听感上仍是连续播报，只是首包比方案 A 慢。
- 桌面 Tauri 场景：sidecar 随内嵌服务器由 setup 脚本安装到用户 venv（同 docling/python 模式）。

### 延迟预算（对照云端实测）

| 阶段 | 云端实测（loopback） | 方案 A 目标 | 方案 B 目标 |
|---|---|---|---|
| ASR 就绪（asr_ready） | 296ms | <500ms（本地连接） | <500ms |
| partial 上屏粒度 | ~300–600ms | chunk 600ms 可调至 320ms | ~320ms |
| 语音结束→asr_final | ~700ms（VAD 尾判） | VAD 尾判 500–800ms（可调） | 同左 |
| TTS 首包（ttfa） | 572–716ms | **<300ms**（CosyVoice2 GPU） | <1.5s（首句 CPU 合成） |
| 合成速度 | 3.6× 实时 | ≥3× 实时 | ≥1.5× 实时 |

> 双路输出下「开口延迟」主要由改写轮决定（详情流结束 + ~1s 改写 + ttfa），
> 本地化后 ttfa 项在方案 A 反而优于云端；方案 B 首句略慢但后续句无缝衔接。

---

## 4. Sidecar WS 协议（对齐现有事件契约）

### 4.1 ASR `/asr`（16k s16le mono 二进制帧上行，与浏览器→网关格式一致）

上行：binary PCM 帧（网关原样转发，无需重采样）；可选 JSON `{"type":"config","chunk_ms":600,"vad_tail_ms":700}`。

下行 JSON → `AsrEvent` 映射：

| sidecar 消息 | AsrEvent |
|---|---|
| `{"type":"ready"}` | `Ready` |
| `{"type":"speech_started"}` | `SpeechStarted`（barge-in 触发，语义=Omni server_vad） |
| `{"type":"speech_stopped"}` | `SpeechStopped` |
| `{"type":"partial","text":"确认前缀","stash":"暂定后缀"}` | `TranscriptDelta{text,stash}` |
| `{"type":"final","text":"整句"}` | `TranscriptCompleted{transcript}` |
| `{"type":"error","message":…}` / WS close | `Error` / `Closed`（close code 1000 视为良性，沿用 tts.rs 现有约定） |

FunASR 的 online 结果天然有「已确认前缀 + 当前 chunk 暂定」两态，映射 `text/stash` 无损；
sherpa-onnx 用 endpoint 规则产出 final，partial 取当前解码结果。

### 4.2 TTS `/tts`（JSON 文本下行流式喂入，binary PCM 24k 上行）

| 方向 | 消息 | 对应现有 TtsClient 动作 |
|---|---|---|
| 上行 | `{"type":"start","voice":"…","speed":1.0}` | run-task（建会话/选音色） |
| 上行 | `{"type":"text","text":"句子"}`（可多条） | continue-task / append_text |
| 上行 | `{"type":"finish"}` | finish-task |
| 下行 | binary 帧 = PCM 24k s16le mono | `AudioDelta` |
| 下行 | `{"type":"done"}` | `ResponseDone` |
| 下行 | `{"type":"error","message":…}` | `Error` |

- 采样率统一 24k（与浏览器 AudioContext(24000) 一致）；sherpa-onnx vits 原生 22.05k/16k，
  sidecar 内重采样到 24k 后下发，网关与前端零改动。
- 打断 = 网关直接 drop 连接（现有语义），sidecar 检测到断连立即停止推理释放资源。

---

## 5. jcowork 代码改动清单

| # | 位置 | 改动 |
|---|---|---|
| 1 | `jcowork-voice/src/config.rs` | `VoiceConfig` 增加 `backend: "cloud" \| "local"`（默认 cloud）、`local_asr_url`、`local_tts_url`、`local_voice`；`is_configured()` 按 backend 分支（local 不需要 api_key/workspace）；env：`JCWORK_VOICE_BACKEND`、`JCWORK_VOICE_LOCAL_ASR_URL`、`JCWORK_VOICE_LOCAL_TTS_URL` |
| 2 | `jcowork-voice/src/local_asr.rs`（新） | `LocalAsrClient`：连 sidecar `/asr`，转发 PCM，按 §4.1 映射为 **同一个 `AsrEvent`** |
| 3 | `jcowork-voice/src/local_tts.rs`（新） | `LocalTtsClient`：按 §4.2 实现 `append_text/finish`，产出 **同一个 `TtsEvent`** |
| 4 | `jcowork-voice/src/lib.rs` | 导出新客户端；可提供 `enum AsrBackend/TtsBackend` 统一句柄，或在 gateway 工厂处分支 |
| 5 | `jcowork-gateway/src/voice.rs` | 仅两处工厂分支：会话建立时按 `cfg.backend` 选 Omni/Local ASR；`ensure_tts` 内选云端/Local TTS。**双路输出、barge-in、voice_stage 日志全部原样复用**（stage 名不变，`data` 里加 `backend` 字段便于归因对比） |
| 6 | `GET/PUT /api/admin/voice` + Settings 语音卡片 | 增加「后端：云端 / 本地」切换与本地服务地址、音色字段；local 模式下隐藏 DashScope key/workspace 必填校验；`GET /api/voice/config` 的 enabled 判定同步分支 |
| 7 | `services/voice-asr/`、`services/voice-tts/`、`services/voice-lite/`（新） | app.py + 锁版本 requirements + Dockerfile（照抄 docling 模式） |
| 8 | `scripts/setup-voice.sh/.ps1`（新） | venv 安装 + 模型下载（ModelScope 优先，HF 镜像兜底）+ 就绪标记，幂等 |
| 9 | `docker-compose` / Makefile | 增加 voice 服务（GPU profile）与 `make voice-lite`（CPU profile） |

改动量估计：Rust 侧 ~600 行（两个新客户端 + 配置/工厂分支 + 测试），Python sidecar ~400 行，
前端 Settings ~100 行。**gateway 编排与前端语音 UI 不动。**

---

## 6. 音色方案（替代 longanlingxin_v3.1）

- 方案 A：CosyVoice2 零样本克隆——录 3–10s 参考音频（或选用开源参考音色），
  `local_voice` 存参考音频路径/预置音色名；支持语速参数。可在 Settings 上传参考音频。
- 方案 B：播报风格定格为单一 persona——Apple Silicon 固定 Qwen3-TTS Uncle_Fu（低沉醇厚成熟男声）
  + 新闻联播播音风格 instruct（`VOICE_LITE_TTS_INSTRUCT` 可改），忽略 gateway 的 `local_voice` sid，
  保证整通电话音色/风格一致；`VOICE_LITE_TTS_VOICE` 可换固定音色。Qwen3-TTS 缺失时回退
  Kokoro zf_001（同样单一音色）；其他平台 vits-melo-tts-zh_en 固定 sid 0；无需克隆。
- 许可注意：克隆他人音色需取得授权；参考音频仅存本机 `JCWORK_DATA_DIR`，不出内网。

---

## 7. 风险与回退

| 风险 | 缓解 |
|---|---|
| CPU 机器 TTS 首包慢（方案 B） | 句子级流式掩盖；Settings 可一键切回 cloud（配置热切换已支持，无需重启） |
| 中文识别率不及云端 Omni | Paraformer 中文基准接近；保留 cloud 后端做 A/B；`voice_stage` 加 backend 字段常态化对比 asr_final 耗时与人工抽检 |
| 显存/内存不足 | 方案 A 需 ≥6GB 显存（TTS）+ ~2GB（ASR）；不足自动降级方案 B；sidecar 健康检查失败时 Settings 显示不可用原因 |
| 模型许可 | 主路线全 Apache/MIT/ModelScope 可商用；Fish-Speech/ChatTTS 权重非商用，仅列备选不入默认 |
| sidecar 崩溃 | 网关现有 Error/Closed → toast 路径复用；setup 脚本 + 健康端点 `/health`；WS close 1000 良性语义沿用 |
| 依赖体积 | sherpa-onnx 方案 ~几百 MB；CosyVoice2 权重 ~1–2GB；均缓存数据目录，不入 git |

**回退策略：`backend` 是配置项而非编译开关，任何时刻可在 Settings 切回云端，零代码回滚。**

---

## 8. 实施顺序与验收

1. **M1**：config/backend 开关 + `LocalAsrClient`/`LocalTtsClient` + 单测（mock WS server，
   覆盖 partial/final/barge-in/断连、PCM 透传、finish 时序）。
2. **M2**：`services/voice-lite`（sherpa-onnx 单进程）+ setup 脚本 → Mac 本机跑通。
3. **M3**：`services/voice-asr` + `services/voice-tts`（GPU 档）+ compose profile。
4. **M4**：Settings UI + admin API + `voice_stage` backend 字段 + 文档。

验收（复用既有 loopback 回路脚本与 barge-in 断言）：

- [x] 合成语音喂入 → partial 流式上屏 → asr_final 文本与语料一致（方案 B 实测，见 §9）
- [x] 双路输出：聊天详情完整，TTS 播报为改写稿；`spoken_start/spoken_first_text/tts_*` 落盘齐全
- [x] barge-in：播报中打断无残留音频（stale=[]），新一轮独立播报
- [x] 延迟达标：方案 B 实测 ttfa 207–832ms（优于 <1.5s 目标），CPU 合成 3.3× 实时
- [x] Settings 云端↔本地热切换不重启即生效；云端故障自动回退（`backend_fallback` 落盘）
- [x] `cargo test -p jcowork-voice`（19）+ gateway voice 单测（3）+ api_integration（60）全绿

---

## 9. 方案 B 实测记录（2026-11-25，MacBook Air M 系列，纯 CPU）

环境：sherpa-onnx 2.0.3（streaming zipformer bilingual zh-en int8 + silero VAD + vits-melo-tts-zh_en），
sidecar 端口 50061；回路脚本用 sidecar 自身 TTS 合成测试语音（24k→16k 重采样）喂入 /api/voice。

| 阶段 | 结果 | 关键数据（voice_stage 落盘） |
|---|---|---|
| 本地全链路 | PASS | asr_ready 4ms；partial 5 次；asr_final 2328ms；ttfa **207ms**；8.1s 音频合成 2435ms（3.3× 实时） |
| 云端故障自动回退 | PASS | 云端 URL 指向死端口：1ms 内 `backend_fallback{component:asr,source:connect}`，TTS 同样回退；通话不中断 |
| 播报中打断 | PASS | 首包 5.48s 时喂第二句 → 5.86s tts_cancel；宽限窗外无残留音频；turn1 无 tts_done（合成被取消），turn2 独立播报 |

实现中的适配点：sherpa-onnx 2.x 移除了高层 `Vad` 包装，sidecar 用 `VadModel.is_speech` 窗口分类 +
滞回（≥150ms 连续语音触发 speech_started，≥300ms 静音触发 speech_stopped）实现 barge-in；
ASR 尾判用 endpoint 规则（rule2 0.7s）对齐云端 server_vad 手感。

运维：`make setup-voice-lite`（venv + 模型下载，幂等）→ `make voice-lite`（前台运行）；
健康探针 `GET http://127.0.0.1:50061/health` 返回 `{asr, tts}` 就绪状态。桌面端需另行启动该
sidecar（不随 Tauri 进程）；未启动时云端模式不受影响，仅回退/本地模式不可用。

### 9.1 本地识别质量归因与模型更换（2026-11-25 晚）

现象：真实麦克风下本地 ASR 出现重复字与错字（"一下语言严大大大模型型的最新进正阵进展展"），
同一句云端识别完全正确。归因实验（同一音频喂三条路径：无 endpoint 整段解码 / endpoint+reset /
sidecar 实时 WS）输出完全一致 → **排除链路（重复喂入、reset 错位、VAD、前端采集）**；
换 fp32 后重复字消失但仍有同音错字 → **根因是模型：2023-02 版 zipformer 中文能力弱 + int8 量化放大重复字**。

对照（参考句"介绍一下大语言模型的最新进展。"）：

| 模型 | 识别结果 |
|---|---|
| zipformer int8（原配置） | 介绍一下大语炎炎摹模型的最新进展站（重复字） |
| zipformer fp32 | 介绍一下大雨言模型的最新进展（同音错字） |
| **paraformer fp32（现配置）** | **介绍一下大语言模型的最新进展（零错字）** |

更换后 sidecar 实时链路复验：参考句整句正确；真人样本 0/1/2.wav 整句完整出 final（含尾句），
RTF≈0.03（30× 实时），CPU 余量充足。已知取舍：paraformer 导出源自 zh-cn 通用模型，中英混读时
英文弱于 zipformer（小写、偶发错词）；本地模式以中文优先，混读场景建议云端。
模型目录：`sherpa-onnx-streaming-paraformer-bilingual-zh-en`（主）与 zipformer（fp32 备选），
`setup-voice-lite.sh` 两者都下载；sidecar 启动日志 `ASR ready: streaming-paraformer…(fp32)` 可确认生效。

### 9.2 本地 ASR 升级 Qwen3-ASR-1.7B（5-bit MLX）（2026-11-26 凌晨）

动机：§9.1 的 paraformer fp32 中文整句零错字，但中英混读弱（导出源自 zh-cn 模型）。
Qwen3-ASR 为 LLM 级 ASR（中/粤/英/日/韩等 11 语），混读与口音鲁棒性显著更强。

链路：`mlx-audio==0.6.8` 加载 `mlx-community/Qwen3-ASR-1.7B-5bit`（仅 Apple Silicon）。
Qwen3-ASR 是整句识别，故 silero-VAD 兼任切段器：语音 onset 开始收音（带 0.32s pre-roll），
尾静音 0.7s 出整句 final（与云端 server_vad / paraformer rule2 同手感）；收音期间每增长
1s 音频对增长缓冲节流重译出 partial（有任务在飞则跳过，按段 generation 丢弃过期 partial）；
30s 强制切段。barge-in 的 speech_started/stopped（0.15s/0.3s）与 WS 契约完全不变，网关零改动。
回退：非 Apple Silicon / MLX 模型缺失 / 加载失败 → sherpa streaming paraformer（zipformer 备选）；
`VOICE_LITE_ASR=sherpa` 可强制走旧路做 A/B。

实测（MacBook Air，同一批测试音频）：

| 路径 | 识别结果 |
|---|---|
| paraformer fp32 实时链路（混读样本） | 好这是第一种第二种叫呃与 always o s 什么意思啊（英文碎词） |
| **Qwen3-ASR 5-bit 实时链路（同样本）** | **这是第一种，第二种叫呃，与always，always什么意思啊？** |
| Qwen3-ASR 5-bit 整句（混读参考） | 昨天是 Monday. Today is 周二. The day after tomorrow 是星期三.（零错） |

性能：加载 2.6s（含 Metal warmup）；整句推理 0.28–0.42s（RTF 0.04–0.06）；
实时链路 final 延迟 ≈ 音频结束后 1.1–1.3s（0.7s 尾判 + 整句推理）；
探针 11 partial / 3 final、barge-in 边沿齐全、final 后无过期 partial。
取舍：final 比流式尾判多 ~0.4s 整句推理成本；partial 为整句重译，迭代间措辞可能跳变
（自动语种检测），以 final 为准；权重内存 +~1.2GB。
模型目录 `Qwen3-ASR-1.7B-5bit`；`setup-voice-lite.sh` 在 Apple Silicon 经 huggingface.co
（不可达时自动换 hf-mirror.com）下载；启动日志 `ASR ready: Qwen3-ASR-1.7B-5bit (MLX)`、
`/health` 的 `asr_backend=qwen` 可确认生效。

### 9.3 双播报归因 + TTS 音色/响度修复（2026-11-26）

**现象一：一个问题两次播报。** 日志（`voice_stage`）显示同一台机器两个账号的会话同时在跑：
admin 会话 16:17:14 开始且未挂断，jhx02 会话 16:17:52 加入；同一句话两边各出一条
asr_final（相隔 ~180ms）、各走一轮 agent + tts_connect，两个扬声器同时播报且互相 barge-in。
根因在客户端：App 为保持后台任务流式，把每个账号的 Chat **全部挂载**（仅隐藏非活跃），
隐藏账号的 VoiceCall 麦克风/扬声器/WS 仍然存活。修复（单浏览器单活通话）：

- VoiceCall 模块级 claim 总线：新通话启动即挂断本标签页其他所有 VoiceCall，并经
  `BroadcastChannel('jcowork-voice-call')` 挂断同源其他标签页的通话；
- Chat 新增 `accountActive`：切换账号时关闭该账号的通话（视图切换不影响）。

**现象二：声音忽大忽小。** melo VITS 逐句响度漂移实测：同一批 6 句 RMS 0.0078–0.0679，
最大/最小 **8.75×**（短句「嗯」几乎听不见，长句偏响）。修复：sidecar 对每句合成输出做
响度归一（有声段 RMS → 0.10 ≈ -20dBFS，峰值限幅 0.95，首尾 5ms 淡入淡出防咔哒声），
两个 TTS 后端统一生效。归一后 6 句 RMS 比值 1.00（std 0.0001）。

**现象三：音色不好。** Apple Silicon 上 TTS 升级为 Kokoro-82M-v1.1-zh（MLX，
FluidInference 转换，Apache-2.0），melo 保留为非 Apple 平台/加载失败兜底；
`VOICE_LITE_TTS=melo` 可强制 A/B。接入中解决的两个兼容问题（均已验证）：

1. **权重布局**：该转换的 conv 权重已是 MLX (out,k,in) 布局，mlx-audio 0.6.8 的
   sanitize 方核启发式会再转置一次 → 按模型参数形状精确还原 93 个张量，strict 加载通过。
2. **G2P 前端**：v1.1-zh 用注音符号词表（171 符号），必须 `misaki.ZHG2P(version='1.1')`；
   mlx-audio 默认的 legacy G2P 输出 IPA+声调箭头，词表静默丢弃这些符号 → 语音破碎
   （「气温二十五度」听成「七万日元」）。sidecar 加载后替换 pipeline.g2p 为 1.1 前端；
   英文混读用 misaki 自带 gold/silver 词典 + 字母拼读兜底（不引 spacy/espeak）。

实测（MacBook Air，ASR 回环客观验证：Kokoro 合成 → 24k→16k → Qwen3-ASR 转写）：

| 项 | 结果 |
|---|---|
| 音色正确性 | 4 音色 × 5 句（含中英混读「介绍一下GPT模型」）**20/20 逐字精确** |
| 合成速度 | RTF 0.04–0.05（20–25× 实时） |
| /tts WS 首包 | 52–456ms（6 句，含长句），优于 <1.5s 目标 |
| 响度稳定性 | 归一后逐句 RMS 恒为 0.1000（比值 1.00）；melo 兜底同样归一 8.75×→1.00× |
| 客户端 | `tsc` + `vite build` 通过；双账号回归见下 |

双账号/跨标签页通话回归（已实测，2026-11-26）：

- **账号切换**：A 通话中切到 B 再发起 → A 的 VoiceCall 被 claim 挂断。gateway `voice_stage`
  会话严格串行：admin start 23:16:14→end 23:16:57、jhx02 start 23:17:29→end 23:17:43、
  admin start 23:18:11→end 23:18:25，任一时刻仅一个活跃会话（对照修复前两会话重叠数分钟、
  同句双 asr_final/双 tts_connect）。
- **跨标签页**：Playwright 同 context 双页（独立 JS 运行时，模块级 peer 集合不互通，仅
  BroadcastChannel 协调）6/6 断言通过、零控制台错误：B 发起→A 挂断、A reclaim→B 挂断、
  显式挂断归零。gateway 会话交接间隔仅 2–5ms（A end 01:28:57.578→B start 01:28:57.583；
  B end 01:28:59.696→A start 01:28:59.698），无重叠、无并行播报。
模型目录 `Kokoro-82M-v1.1-zh-mlx`（setup 脚本 Apple Silicon 自动下载，hf-mirror 兜底）；
启动日志 `TTS ready: Kokoro-82M-v1.1-zh (MLX)`、`/health` 的 `tts_backend=kokoro` 可确认生效。

### 9.4 本地 TTS 升级 Qwen3-TTS-1.7B（8-bit MLX）（2026-11-26）

**动机**：在 Kokoro 基础上进一步提升音色自然度与中英混读能力。Qwen3-TTS-12Hz-1.7B-CustomVoice
（`mlx-community/...-8bit`，Apache-2.0）是 codec-LM TTS（talker 语言模型 + speech_tokenizer 解码器），
24kHz 输出，预置说话人 Vivian/Serena/Uncle_Fu/Dylan（中文）等，无需克隆。

**接入**：`app.py` 新增 `_load_qwen3_tts()` 为主 TTS，加载失败回退 Kokoro，再回退 melo；
`VOICE_LITE_TTS=qwen3|kokoro|melo`（默认 auto=优先 qwen3）；音色策略见 §9.5/§9.8（单一 persona 定格，现为新闻联播播音风）。
响度归一、24k 重采样、40ms 分帧为所有后端共用。

**下载坑（已修复）**：huggingface.co 不可达、hf-mirror 大文件限速（~360KB/s），改用 ModelScope CN CDN
（8 worker×64MB 并行 Range + 断点续传 + 重试）。**ModelScope files API 的 `Size` 字段返回 safetensors
数据段大小（不含 header）**，致 model.safetensors 少下 109827 字节、加载报 `invalid data offsets`；
改用 `Range: bytes=0-0` 的 `Content-Range` 探真实总大小（2393308931），setup 脚本已同步修正并加尺寸断言。

**客观验证**（MacBook Air，ASR 回环：Qwen3-TTS 合成 → 24k→16k → Qwen3-ASR 转写，4 音色×5 句=20 例）：

| 指标 | 结果 |
|---|---|
| ASR 回环精确 | 19/20；唯一 miss（Dylan 读「GPT」→ASR 听成「JPD」）为偶发，重测 3/3 通过（Vivian 亦 3/3） |
| RTF（离线） | mean 0.468、max 0.686（首句暖机），稳态 ~0.44（快于实时） |
| 响度稳定性 | 归一后逐句 RMS 恒 0.1000，std=0.0000（无忽大忽小） |
| `/tts` WS 探针（5 句） | 全部 done、帧长恒 1920 字节（40ms）；TTFA mean 1.5s/max 2.2s（随句长），RTF mean 0.537 |
| 加载 | 2.5s，sample_rate=24000；启动日志 `TTS ready: Qwen3-TTS-12Hz-1.7B-CustomVoice-8bit (MLX)`、`/health` `tts_backend=qwen3` |

**依赖**：无新增——CustomVoice 预置说话人路径不走 ref_audio/`load_audio`，故无需 soundfile；
mlx-audio==0.6.8 已含 `qwen3_tts`。模型目录 `Qwen3-TTS-12Hz-1.7B-CustomVoice-8bit`（~3GB：
model 2.39GB + speech_tokenizer 682MB），setup 脚本 Apple Silicon 自动下载。

### 9.5 播报风格定格：单一少女音色 + 幽默风格（2026-11-26，已被 §9.8 取代）

**问题**：初版 sid 按序映射 Vivian/Serena/Uncle_Fu/Dylan 四个说话人（含大叔/方言男声），
切换 sid 音色跳变；默认采样 temperature=0.9 句间韵律漂移大，风格不一致。

**方案**（app.py）：
- 固定 **Vivian**（官方描述 “Bright, slightly edgy young female voice”，最贴合少女+幽默）；
  忽略 gateway sid；Kokoro 兜底固定 zf_001、melo 固定 sid 0——所有后端单一音色。
- instruct 风格指令（CustomVoice 支持中文自然语言）：“用幽默俏皮的少女语气说话，语调活泼自然，
  带一点机智的调侃感，节奏轻快。”；`VOICE_LITE_TTS_INSTRUCT` 可覆盖。
- temperature 0.9→0.6 降低句间韵律漂移；空音频（低概率采样失手，实验实测约 1/14）自动重试一次。

**验证**（`/tts` WS 实测，8 句×4 个不同 sid，旧代码会出 4 种音色）：

| 指标 | 结果 |
|---|---|
| ASR 回环 | 8/8 精确（instruct+降温后可懂度无损） |
| 音色一致性 | 各 sid 基频中位数 261/298/253Hz，同处少女音区（对照 Uncle_Fu ~125Hz）；合并 391 帧中位 263.7Hz；句间中位 F0 差异为疑问句上扬等自然韵律，非说话人切换 |
| TTFA | mean 1.73s（instruct 略增首包，仍句子级流式） |
| 空音频 | 0 次告警（重试护栏在位） |

### 9.6 ASR 语义决策门：杂音不进 Agent（2026-11-26）

**问题**：ASR final 之前只有“非空 + ≥100ms”过滤，麦克风杂音/语气词/识别幻觉
（实测日志里出现“嗯。”“简直是不可思议的，这样啊。”）会直接触发 Agent 回合。

**方案**（gateway `voice.rs`，ASR final 之后、Agent 之前）：
1. 启发式预过滤 `obvious_noise`：纯标点/空白、≤3 个纯语气词（嗯/啊/呃/哦…）直接拒绝，零延迟。
2. LLM 决策模型 `semantic_gate`：同一会话模型短 prompt 判 YES/NO（有意义的问题/请求/
   陈述/简短指令→YES；杂音幻觉/语气词堆砌/无法理解的碎片→NO；拿不准→YES），6s 超时。
3. **fail-open**：仅当流完整结束且首词为 NO 才拒绝；超时/报错/无法解析一律放行，模型故障不会让用户“失声”。
4. 拒绝时发 `asr_ignored` 事件（前端清掉 partial 气泡、保持 listening，不产生聊天消息）；
   决策写入 JSONL `voice_stage asr_gate {decision, reason, gate_ms, text}` + `llm_request` 可审计。
5. `JCWORK_VOICE_SEMANTIC_GATE=off` 可关闭。代价：每句多一次短 LLM 调用（实测 ~1.3s）。

**验证**（独立 jcowork-server :8080，三段合成语音分别灌入 /api/voice）：

| 输入 | 结果 |
|---|---|
| 语气词“嗯……啊……嗯。” | 3 段全部 `asr_ignored`（启发式，gate_ms=0），无 Agent 回合 |
| 无意义碎片“那个就是然后嗯这个。” | `asr_ignored`（LLM 判 NO，gate_ms≈1255） |
| 正常问题“你好，请用一句话介绍一下你自己。” | `asr_final` 精确 → Agent 真实回复 → TTS 9.52s 音频 |

另：全链路播报基线（桌面网关 :3000）PASS——ASR 精确、回复正常、TTS 音频 RMS 0.0625、
ASR 反解播报与改写稿一致；单元测试 voice 6/6（含决策门 3 例）。
注意：默认模型 moonshot:kimi-k2.6 的 API key 已失效（401），验证改用 deepseek:deepseek-v4-flash；
用户需在设置里更换默认模型或更新 Moonshot key。

### 9.7 语音链路加固：A1 回声消除 + A2 确认式抢话 + A4 声纹门禁（2026-11-28）

**问题**：jhx02 日志（11-28）证实 TTS 全天 `tts_first_audio`=0——每次首包前都被 `barge_in`
掐断，触发源是扬声器回声/旁人说话被麦克风收回。三道防线按信号流顺序生效，全部 fail-open
（任何新模块故障放行/保持旧行为，绝不让人“失声”）：

```
麦克风 → [A1 回声消除@sidecar] → VAD/ASR → final(+声纹)
       → [A4 声纹门禁@网关] → [语义决策门(§9.6)] → [A2 确认式抢话@网关] → Agent → TTS
```

**A1 服务端回声消除**（app.py）：sidecar 自己合成 TTS，持有完美参考信号。
- `/tts` worker 在发送每帧 PCM 前把 24k→16k 重采样帧追加进全局 `EchoReference` 环形缓冲（最近 20s）。
- FFT 互相关在 0–2s 窗口搜索麦克风与参考的对齐延迟（覆盖浏览器播放队列+设备+网络往返），
  锁定判据相关度 0.6/0.7 + 连续 3 次一致的滞回，锁定后 ±50ms 微调。
- 512 抽头（32ms 尾长）时域 NLMS 逐样本对消，残差送 VAD；双讲保护：麦克风能量显著高于
  参考预测时冻结自适应；`echo_dominant`（相关 >0.75）帧不产生 `speech_started`，AEC 开启时
  VAD 起始滞回 0.25s。每 10s 日志输出 ERLE 便于归因。
- `VOICE_LITE_AEC=off` 关闭；`/health` 增加 `aec` 字段。参考缓冲全局共享，
  本地单机单活跃通话场景成立（多用户并发通话不适用）。

**A2 确认式抢话**（gateway `voice.rs`）：把“丢 TTS/中止任务”从 VAD 瞬时边沿推迟到
final 通过全部门禁之后。
- `SpeechStarted` 只记 `voice_stage barge_in_candidate`，不再 abort/`tts_cancel`/`user_speaking`；
  partial 气泡照常显示。
- final 通过门禁 → 完整抢话（abort 旧任务、丢 TTS、`tts_cancel`+`user_speaking`、清
  spoken/segmenter），记 `barge_in_confirmed`，再开新回合。
- **被拒 final（杂音/非主人）什么都不做，TTS 继续播**——jhx02 问题的直接修复。
- `JCWORK_VOICE_BARGEIN=instant` 恢复旧行为。代价：真打断生效延迟 ≈ 0.7s 端点 + 0.5s ASR
  + 1s 门禁 ≈ 2.2s；“停”等指令走同一路径。前端 `voiceClient.ts` 无需改。

**A4 声纹门禁**（主人识别，仅本地 ASR 路径；云端 Omni 无段音频回传，spk 缺失自动跳过）：
- 模型：3D-Speaker **CAM++ 中文**（sherpa-onnx 格式，~28MB，CPU 实时），
  `scripts/setup-voice-lite.sh` 下载（GitHub releases 主源 + hf-mirror 兜底），存
  `~/.jcowork/data/models/voice-lite/3dspeaker-campplus-zh/`；加载失败→声纹整体跳过。
- sidecar：`/asr` 两条路径（Qwen/sherpa）的 final 事件附带 `"spk"`（该段音频 192 维
  L2 归一化嵌入，base64 float32 ~1KB）；新增 `POST /embed`（base64 16k s16le → 嵌入）供注册用；
  `/health` 增加 `spk` 字段。
- 网关：每用户注册库 `{data_dir}/{user_id}/voiceprint.json`（平均归一化嵌入+时间+样本数）；
  `GET/POST/DELETE /api/voice/voiceprint`（普通用户鉴权，POST 逐条调 sidecar `/embed`，
  平均+归一化后原子落盘）。
- 门禁位置：启发式之后、LLM 语义门之前（本地余弦 ~0ms，先挡非主人省 LLM 开销）。
  已注册且 spk 存在时 cosine < 阈值 → 拒绝，发 `asr_ignored`，记
  `asr_gate {reason:"voiceprint", score}`；未注册/spk 缺失/存储损坏/维度不符一律跳过。
- 阈值 `VoiceConfig.voiceprint_threshold` 默认 **0.5**，env `JCWORK_VOICE_SPK_THRESHOLD`
  可覆盖（0.0–1.0）。CAM++ 对短于 1s 的片段判别力弱，短指令（“停”）声纹失败时 fail-open 放行。
- 注册 UI：设置页“声纹门禁”卡片（所有用户），引导录 3 句（每句 ~5s，浏览器解码重采样
  16k PCM 上传），需安静环境；支持重录/删除，zh/en 文案。

**验证**：

| 项目 | 结果 |
|---|---|
| A1 回环（TTS 句延迟 150–400ms、增益 0.5 叠噪灌回 /asr） | 8/8 无 `speech_started`/无 final；离线 ERLE 30.8dB；真人问题混回声仍精确识别；`AEC=off` 恢复旧行为 |
| A2 单测 | 被拒 final 后 TTS 会话保留；通过 final 后 TTS 丢弃+任务 abort；`instant` 开关回退旧行为 |
| A4 sidecar 实测 | `/embed` 192 维单位范数；400/422 错误分支正确；`/asr` final 携带 spk，与 `/embed` 同句 cosine 0.77–0.84 |
| A4 网关单测 | 门禁四分支（高/低分、未注册、spk 缺失）+ 损坏存储 fail-open + 阈值边界 + 平均归一化，6/6 |
| 注册 API 集成测试 | 401/400 校验、3 样本注册落盘、真人放行/陌生人 `asr_ignored`/无 spk 放行、DELETE 幂等、模型未加载 503 |
| 全量回归 | jcowork-gateway 139 lib + 62 integration 全绿；jcowork-voice 21/21；`tsc --noEmit` 无错 |

---

### 9.8 播报风格改为新闻联播播音风（2026-12-06）

**需求**：用户要求 TTS 播报改为标准新闻联播语气风格，取代 §9.5 的幽默少女 persona。

**方案**（app.py，仅 sidecar，无需重编网关/App）：
- 固定音色 Vivian → **Uncle_Fu**（官方描述“音色低沉醇厚的成熟男声”，最贴近新闻联播男主播）；
  仍忽略 gateway sid，Kokoro/melo 兜底不变；`VOICE_LITE_TTS_VOICE` 可换（如 Serena 女声）。
- instruct：“新闻联播播音员风格，普通话标准，庄重沉稳，字正腔圆，节奏平稳。”；
  `VOICE_LITE_TTS_INSTRUCT` 可覆盖。**instruct 必须精简**：逐句预填充，66 字长版实测首包
  5.1s，26–31 字短版 3.0s（+2s 延迟）；temperature 0.6 与空音频重试护栏沿用。

**验证**（/tts + /asr WS 实测）：

| 指标 | 结果 |
|---|---|
| 音色注册 | sid=0/3 中位 F0 220/218Hz，同处男声区（旧 Vivian 少女音 ~260Hz，旧 Uncle_Fu 对照 ~125Hz；播音风提亮属正常韵律） |
| ASR 回环 | 同一 PCM 灌 3 次：2 次逐字精确、1 次仅丢句首“各位”（探针无前置静音的 VAD 起始伪影）；多次合成偶发 1 次采样波动（重复/丢词），与旧 persona 的低概率失手同类，重试护栏在位 |
| TTFA | 长句（31 字）~3.8s；短句更快；与旧 persona 基线相当（机器负载影响绝对值） |
| 响度 | 归一后 RMS 0.066，逐句稳定 |

注意：本改动只改**音色与语气**；播报文稿仍由网关口语化改写器/a2ui speech 生成，
如需连文稿也改成新闻播报体（“本台消息…”）需另改 voice.rs 改写提示词与技能 speech 指引。

---

## 附：选型速查

| 场景 | ASR | TTS | 硬件 |
|---|---|---|---|
| 有 GPU 的服务器（推荐，体验≈云端） | FunASR paraformer-zh-streaming + FSMN-VAD + 标点 | CosyVoice2-0.5B（流式 + 克隆） | ≥6GB 显存 |
| Mac（Apple Silicon） | Qwen3-ASR-1.7B-5bit（MLX）+ silero-VAD 切段 | Qwen3-TTS-12Hz-1.7B-CustomVoice（8-bit MLX，响度归一；Kokoro 兜底） | 统一内存 ~4.5GB |
| 纯 CPU / 内网低配机 / 非 Apple Mac | sherpa-onnx streaming paraformer zh-en（fp32）+ silero-VAD | sherpa-onnx vits-melo-tts-zh_en | 内存 ~2GB |
| 未来纯闲聊全双工（不在本期） | MiniCPM-o 4.5 / GLM-4-Voice（端到端，绕过 agent，慎用） | — | ≥12GB 显存 |