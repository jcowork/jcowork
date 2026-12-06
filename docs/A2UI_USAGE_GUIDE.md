# A2UI 生成式界面使用说明

> 适用版本：`builtin:gen_ui` 技能（a2ui 协议 v1）。
> 载体：Web 聊天列表 + 全双工语音通话。界面描述与渲染解耦——模型只输出
> 结构化 JSON 描述，宿主按固定组件注册表校验后用原生组件渲染，**不执行任何
> 模型生成的 HTML/CSS/JS**。

---

## 1. 快速开始

### 1.1 启用技能

在「技能广场」中启用 **生成式界面**（`builtin:gen_ui`）。启用后技能提示词会
注入系统提示，模型即学会在合适的回答中输出 a2ui 界面。

### 1.2 用什么样的提问触发界面

技能内置「决策门」：回答本质上是一个**可交互界面**时才用 a2ui，纯叙述仍用
普通 Markdown。其中「方案/推荐/对比/挑选」类请求是**硬性规则**：只要回答给出
≥2 个候选项，就必须用 `option-list`（或 `time-slots`）卡片呈现，不允许只用文字
罗列；要求「简短回答」也不豁免（一句话 + 一张卡片）。以下类型的请求最容易触发：

| 场景 | 示例提问 |
|---|---|
| 参数调节 | 「帮我调一下客厅空调」「把音量调小一点」 |
| 选项对比与挑选 | 「对比这三款扫地机器人，让我选一个」「给我几个周末出游方案」 |
| 数据概览 | 「看看这个月的开支情况」「展示最近一周的睡眠趋势」 |
| 任务进度 | 「我的报销流程走到哪一步了」 |
| 需要确认的操作 | 「帮我下单这个商品」「预约明天下午的会议室」 |

知识问答、长文写作、代码解释不会（也不应该）生成界面。

### 1.3 界面到达后你能做什么

- **拖动/切换控件**（滑块、开关、下拉、标签、时段）：值实时回传，助手在下一
  回合能看到你的调整，但**不会**每动一下就回复一次。
- **点按钮**：发起一个真正的助手回合；有代价的操作（支付/删除/发送/下发设备
  指令）会先弹**二次确认**。
- **🔊 重播**：每张卡片右上角可重播该界面的播报稿（speech）。
- 易变数据卡片带 `dataAsOf`（数据核对时间）；超过 `ttlSeconds` 后卡片标记
  **已过期**，应让助手重新取数，不要基于过期数据决策。

---

## 2. 工作原理（30 秒版）

```
模型回复正文
  ├─ 普通 Markdown ──────────────→ 照常渲染（语音通话中被口语化改写后播报）
  └─ ```a2ui 围栏 + JSON 描述 ──→ 宿主校验（注册表白名单 + 资源上限）
                                   ├─ 通过 → 原生组件渲染成卡片
                                   └─ 失败 → 降级为纯文本卡片（附原因）
用户交互 → ui_event（三类严格分离）
  ├─ value   控件变化，防抖 220ms 回传，只更新会话上下文，不触发回合
  ├─ action  按钮点击，幂等 requestId，触发助手回合（忙时拒绝、可重试）
  └─ context 浏览信号，仅供个性化参考，永远不是指令
```

- 控件当前值会注入系统提示的「**界面实时状态**」区块，并明确标注*非用户指令*。
- 只有以 `[界面动作]` 开头的用户消息才会让助手执行动作。
- 界面状态按会话隔离，重连不丢；24 小时无活动自动清理。
- 流式输出期间未闭合的围栏显示骨架占位，闭合后渐进渲染。

---

## 3. 描述信封（顶层字段）

````
```a2ui
{
  "version": 1,
  "id": "ac-1",
  "title": "空调调节",
  "speech": "空调面板已就绪，当前 26 度制冷。调好温度后点确认，我会下发指令。",
  "ttlSeconds": 600,
  "dataAsOf": "14:32",
  "root": { "component": "stack", "props": { "gap": 12 }, "children": [] }
}
```
````

| 字段 | 必填 | 约束与用途 |
|---|---|---|
| `version` | ✅ | 固定为 `1` |
| `id` | ✅ | ≤64 字符，同一会话内唯一；**更新同一界面可复用 id** 并给出新值 |
| `title` | 建议 | ≤200 字符，卡片标题，也用于动作消息与状态区块 |
| `speech` | 建议 | **播报稿**：1–3 句口语化摘要，≤300 字；语音通话中逐字朗读；不含 Markdown/URL/表情 |
| `ttlSeconds` | 易变数据必填 | 5–3600；到期卡片标记过期 |
| `dataAsOf` | 易变数据必填 | ≤40 字符，数据核对时间（ISO 或 HH:mm） |
| `root` | ✅ | 组件树根节点 |

**资源上限**（超出即整体降级为纯文本卡片）：树深 ≤5、总节点 ≤80、单节点
children ≤24、字符串 ≤2000、动作 payload ≤2000 字节。

---

## 4. 组件注册表（18 个，超出即降级）

### 布局

| 组件 | props |
|---|---|
| `stack` | `direction`(vertical\|horizontal，默认 vertical)、`gap`(0–48)；子节点放 `children` |
| `text` | `text`(必填)、`variant`(title\|subtitle\|body\|caption\|metric) |
| `divider` | 无 |
| `notice` | `text`(必填)、`tone`(info\|success\|warning\|danger) |

### 展示

| 组件 | props |
|---|---|
| `stat-grid` | `stats`: [{label, value}] 1–12 项（value 可为字符串或数字） |
| `kv-list` | `items`: [{label, value}] 1–30 项 |
| `table` | `columns`: [{key, label}] 1–10 列；`rows`: [对象] ≤50 行，字段与 key 对应 |
| `option-list` | `options`: [{id, title, fields?≤8, tags?≤6, action?}] 1–20 项；`mode`(single\|multi\|none)、`bind`、`selectAction`(选完即发的动作) |
| `trend-chart` | `labels`: [字符串] 2–60 个；`series`: [{name, values, color?}] 1–6 条，**values 长度必须等于 labels** |
| `progress` | 二选一：`steps`: [{label, state: done\|active\|todo}] 1–10 步；或 `value` + `max`(默认 100) |

### 控件（都必须带 `bind`：仅限字母数字 `_.-`，≤64 字符）

| 组件 | props |
|---|---|
| `slider` / `stepper` | `bind, min, max, value`(必填数字，min<max)、`step?`、`label?`、`unit?` |
| `toggle` | `bind, value`(必填布尔)、`label?` |
| `select` | `bind, options`: [{value, label}] 1–30 项 |
| `chips` | `bind, options`(同 select)、`value?`: [字符串]（多选） |
| `time-slots` | `bind, slots`: [{id, label, day?}] 1–60 个；`days?`: [{date, label}] ≤14 天分组 |

### 动作

| 组件 | props |
|---|---|
| `actions` | `buttons`: [UiAction] 1–6 个 |
| `confirm-bar` | `summary`(字符串或 [{label,value}] 清单)、`confirm`(UiAction 必填)、`cancel?`(UiAction) |

**UiAction 结构**：

```json
{ "id": "apply", "label": "确认下发", "style": "primary",
  "confirm": "将把空调设为 26°C 并下发指令，确认执行？",
  "payload": { "device": "ac-living" } }
```

- `style`: `primary` | `danger` | `ghost`。
- **带 `confirm` 字段的动作，宿主强制二次确认后才回传**。凡是有代价/不可逆的
  操作必须设 `confirm` 或改用 `confirm-bar`。
- `payload` 是透传给助手的参数（≤2000 字节 JSON）。

---

## 5. 完整示例

### 示例 1：参数调节 + 确认下发（空调）

````
```a2ui
{
  "version": 1,
  "id": "ac-1",
  "title": "空调调节",
  "speech": "空调面板已就绪，当前 26 度制冷模式。调好温度后点确认，我会下发指令。",
  "ttlSeconds": 600,
  "dataAsOf": "14:32",
  "root": {
    "component": "stack",
    "props": { "gap": 12 },
    "children": [
      { "component": "stat-grid", "props": { "stats": [
        { "label": "室温", "value": "29°C" },
        { "label": "模式", "value": "制冷" }
      ] } },
      { "component": "slider", "props": { "bind": "temp", "label": "目标温度", "min": 16, "max": 30, "step": 1, "value": 26, "unit": "°C" } },
      { "component": "toggle", "props": { "bind": "eco", "label": "节能模式", "value": false } },
      { "component": "actions", "props": { "buttons": [
        { "id": "apply", "label": "确认下发", "style": "primary", "confirm": "将把空调设为 26°C 并下发指令，确认执行？", "payload": { "device": "ac-living" } },
        { "id": "cancel", "label": "取消", "style": "ghost" }
      ] } }
    ]
  }
}
```
````

**交互流程**：拖动温度滑块到 24 → value 事件防抖回传（不触发回复）→ 点
「确认下发」→ 二次确认 → 助手收到：

```
[界面动作] 确认下发
界面: 空调调节 (id=ac-1)
动作: apply
参数: {"device":"ac-living"}
界面当前值: {"temp":24,"eco":false}
```

助手执行后回复结果说明 + **更新后的界面**（复用 `id: "ac-1"`，新值、新
speech），失败时用 `notice(tone=danger)` 如实展示原因并保留已调值、给重试按钮。

### 示例 2：选项对比 + 确认栏（挑选方案）

````
```a2ui
{
  "version": 1,
  "id": "trip-pick",
  "title": "周末出游方案",
  "speech": "给你找了三个方案：莫干山民宿两日游、千岛湖骑行、乌镇夜游。点卡片选择，确认后我帮你预订。",
  "ttlSeconds": 1800,
  "dataAsOf": "2026-12-06 10:00",
  "root": {
    "component": "stack",
    "props": { "gap": 12 },
    "children": [
      { "component": "option-list", "props": {
        "mode": "single", "bind": "choice",
        "options": [
          { "id": "mogan", "title": "莫干山民宿两日游", "tags": ["亲子", "温泉"],
            "fields": [ { "label": "人均", "value": "¥680" }, { "label": "车程", "value": "2.5h" } ] },
          { "id": "qiandao", "title": "千岛湖环湖骑行", "tags": ["运动"],
            "fields": [ { "label": "人均", "value": "¥420" }, { "label": "车程", "value": "3h" } ] },
          { "id": "wuzhen", "title": "乌镇夜游", "tags": ["古镇", "夜景"],
            "fields": [ { "label": "人均", "value": "¥350" }, { "label": "车程", "value": "1.5h" } ] }
        ]
      } },
      { "component": "confirm-bar", "props": {
        "summary": [ { "label": "已选方案", "value": "见上方选择" }, { "label": "出行日期", "value": "本周六" } ],
        "confirm": { "id": "book", "label": "确认预订", "style": "primary", "confirm": "将按所选方案预订本周六出行，确认执行？" },
        "cancel": { "id": "regenerate", "label": "换一批", "style": "ghost" }
      } }
    ]
  }
}
```
````

要点：`option-list` 的选择态通过 `bind: "choice"` 回传；`confirm-bar` 的
`summary` 用清单把关键决策信息摆在按钮旁边；「换一批」是无代价动作，不需要
`confirm`。

### 示例 3：数据概览（指标 + 趋势 + 明细）

````
```a2ui
{
  "version": 1,
  "id": "spend-overview",
  "title": "本月开支概览",
  "speech": "本月已支出 4260 元，比上月同期多 12%。餐饮占比最高，趋势图里周三有一笔大额支出，明细在下方表格。",
  "ttlSeconds": 3600,
  "dataAsOf": "2026-12-06 09:30",
  "root": {
    "component": "stack",
    "props": { "gap": 12 },
    "children": [
      { "component": "stat-grid", "props": { "stats": [
        { "label": "本月支出", "value": "¥4,260" },
        { "label": "环比", "value": "+12%" },
        { "label": "预算余额", "value": "¥1,740" }
      ] } },
      { "component": "trend-chart", "props": {
        "labels": ["12-01", "12-02", "12-03", "12-04", "12-05", "12-06"],
        "series": [ { "name": "日支出", "values": [320, 180, 1450, 260, 410, 1640] } ]
      } },
      { "component": "table", "props": {
        "columns": [ { "key": "date", "label": "日期" }, { "key": "cat", "label": "类别" }, { "key": "amt", "label": "金额" } ],
        "rows": [
          { "date": "12-03", "cat": "餐饮", "amt": "¥1,450" },
          { "date": "12-06", "cat": "购物", "amt": "¥1,640" }
        ]
      } }
    ]
  }
}
```
````

要点：数字必须来自工具查询结果，不得编造；`trend-chart` 的每条 series
长度必须与 labels 一致；易变数据给了 `ttlSeconds` + `dataAsOf`。

### 示例 4：任务进度

````
```a2ui
{
  "version": 1,
  "id": "expense-flow",
  "title": "报销进度",
  "speech": "你的报销单已到财务复核环节，前两步都通过了，预计明天到账。",
  "root": {
    "component": "stack",
    "props": { "gap": 12 },
    "children": [
      { "component": "progress", "props": { "steps": [
        { "label": "提交申请", "state": "done" },
        { "label": "主管审批", "state": "done" },
        { "label": "财务复核", "state": "active" },
        { "label": "打款到账", "state": "todo" }
      ] } },
      { "component": "notice", "props": { "text": "复核通过后 1 个工作日内打款。", "tone": "info" } }
    ]
  }
}
```
````

### 示例 5：时段预约

````
```a2ui
{
  "version": 1,
  "id": "meeting-book",
  "title": "会议室预约",
  "speech": "明天下午三点到五点有三个空闲时段，选一个后点确认，我帮你订 8 楼会议室。",
  "ttlSeconds": 300,
  "dataAsOf": "16:00",
  "root": {
    "component": "stack",
    "props": { "gap": 12 },
    "children": [
      { "component": "time-slots", "props": {
        "bind": "slot",
        "days": [ { "date": "2026-12-07", "label": "明天 周一" } ],
        "slots": [
          { "id": "s1", "label": "15:00–15:30", "day": "2026-12-07" },
          { "id": "s2", "label": "16:00–16:30", "day": "2026-12-07" },
          { "id": "s3", "label": "16:30–17:00", "day": "2026-12-07" }
        ]
      } },
      { "component": "actions", "props": { "buttons": [
        { "id": "book", "label": "确认预约", "style": "primary", "confirm": "将预约所选时段的 8 楼会议室，确认执行？", "payload": { "room": "8F-A" } }
      ] } }
    ]
  }
}
```
````

---

## 6. 全双工语音通话中的 A2UI

通话中（点 🎙 发起）界面照常渲染在聊天列表，语音链路额外遵循：

1. **speech 逐字播报**：每个界面的 `speech` 按回复顺序原样朗读（不经口语化
   改写）；其余正文仍被改写后播报。**描述 JSON 在任何路径下都不会进 TTS**
   （包括改写失败兜底）。因此关键结论、数字、下一步建议都要写进 speech。
2. **调控件不打断播报**：value 事件只更新状态，TTS 继续播放。
3. **点按钮 = 语音回合**：切断当前播报（tts_cancel），在本语音通道跑助手
   回合，执行结果通过 speech 口播；聊天列表同时出现 `[界面动作]` 气泡。
4. **语义与聊天完全一致**：幂等（重复点击不重复执行）、忙时拒绝（当前回合
   未完成时点按会提示稍后重试，且**可重试**）、失败单次报错不静音通话。
5. **挂断后自动回切**：界面交互回到聊天通道，控件值无缝延续。

**通话场景的 speech 写法示例**：

> ❌ 「已更新界面状态，详见卡片。」（通话中用户看不到要点）
> ✅ 「空调已设为 24 度并开启节能，指令下发成功。还需要调整风量吗？」

---

## 7. 最佳实践与常见坑

### 给使用者

- 一次回复通常一个界面就够；多个独立界面可并存，但 id 必须互不相同。
- 控件随便调，不会刷屏；**只有点按钮才会让助手干活**。
- 卡片显示「已过期」时，让助手重新取数再决策。
- 卡片降级为纯文本并附原因（如「组件不在注册表内」）时，可直接把原因发给
  助手让它修正描述。

### 给提示词/技能作者

| 坑 | 正确做法 |
|---|---|
| 把文字硬塞进界面炫技 | 遵守决策门：叙述性回答用 Markdown |
| 控件值一变就执行动作 | value 只是上下文；只响应 `[界面动作]` 消息 |
| 有代价操作不设防 | 必须 `confirm` 或 `confirm-bar` |
| 编造界面数字 | 数据来自用户输入或工具结果；拿不到就用 notice 说明 |
| 失败后静默或丢值 | notice(danger) 如实展示原因，保留已调值，给重试按钮 |
| speech 写书面语/读 JSON | 1–3 句口语化结论，≤300 字 |
| 更新界面换新 id | 同一界面复用 id，宿主按 id 对齐状态 |
| 堆砌组件 | 树深 ≤5、节点 ≤80，超限整体降级 |
| 输出注册表外组件/未声明 props | 只用第 4 节的 18 个组件与列出的字段 |

---

## 8. 附录：开发者接线（ui_event 线上格式）

聊天 WS 与语音 WS 均接受 `{"type":"ui_event","event":{...}}`（语音可附
`"model"` 做每事件模型覆盖），宿主回 `{"type":"ui_event_ack","ok":bool,"error":...}`。

```jsonc
// value：控件变化（宿主防抖 220ms）
{ "kind": "value", "uiId": "ac-1", "title": "空调调节", "bind": "temp", "value": 24 }

// context：浏览信号（仅参考）
{ "kind": "context", "uiId": "trip-pick", "event": "inspected", "data": { "option": "mogan" } }

// action：按钮点击（幂等键 requestId；忙时拒绝且不消费键）
{ "kind": "action", "uiId": "ac-1", "actionId": "apply",
  "requestId": "ac-1.apply.lz4k9a.x7f2q1",
  "content": "[界面动作] 确认下发\n界面: 空调调节 (id=ac-1)\n动作: apply\n参数: {\"device\":\"ac-living\"}\n界面当前值: {\"temp\":24,\"eco\":false}" }
```

- `content` 是助手回合的规范用户消息（网关原样执行并持久化，保证重连回放
  指纹一致）；前端由 `buildActionContent()` 生成。
- 服务端状态上限：控件值 ≤40 键、浏览上下文 ≤20 条、幂等窗口 512 个
  requestId、状态 TTL 24h。
- 语音通道动作回合额外下发 `ui_turn`（气泡文本）与 `tts_cancel`（切断当前
  播报）；解析失败/模型不可用时仅回一次 `ack(false)`，不切断播放。

相关源码：`crates/jcowork-gateway/src/gen_ui.rs`（协议/状态/播报切分）、
`web/src/utils/genUi.ts`（校验/事件）、`web/src/components/GenUi.tsx`（渲染）、
`crates/jcowork-skills/src/builtin.rs`（`builtin:gen_ui` 技能提示词）。