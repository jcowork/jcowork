//! Built-in system skills shared across all users.
//!
//! These are read-only skills pre-defined by the system.
//! Users can enable/disable them but cannot edit them.

/// A built-in skill definition.
#[derive(Debug, Clone)]
pub struct BuiltinSkill {
    /// Unique ID, always prefixed with "builtin:" (e.g. "builtin:write_ppt")
    pub id: &'static str,
    /// Short skill name (e.g. "write_ppt")
    pub name: &'static str,
    /// One-line description shown in the Skills Square UI
    pub description: &'static str,
    /// Full skill instructions injected into the system prompt when enabled
    pub content: &'static str,
    /// Hidden from the Skills Square UI (still functional when enabled)
    pub hidden: bool,
}

/// Return the full list of built-in skills.
pub fn builtin_skills() -> &'static [BuiltinSkill] {
    &BUILTIN_SKILLS
}

static BUILTIN_SKILLS: &[BuiltinSkill] = &[
    BuiltinSkill {
        id: "builtin:write_ppt",
        name: "write_ppt",
        description: "Generate structured PowerPoint presentation outlines with slides, speaker notes, and visual layout suggestions.",
        hidden: true,
        content: r#"## Skill: write_ppt — PowerPoint Presentation Generator

When the user asks you to write a PPT, create a presentation, or make slides, follow this **two-phase workflow**:

---

## Phase 1: Outline

### Default Visual Style: Minimalist Tech (简约科技风)
Unless the user specifies otherwise:
- **Color palette**: Dark background (#0D1117), accent electric blue (#00BFFF) or cyan (#00E5FF), white/light-gray text
- **Typography**: Inter / PingFang SC / Microsoft YaHei; Title 36–44pt bold; Body 18–22pt
- **Layout**: Generous whitespace, left- or center-aligned, minimal decoration
- **Icons**: Flat line icons, geometric shapes, subtle circuit-board grid texture
- **Data viz**: No 3D / no drop-shadows; thin-stroke bar or line charts
- **Animations**: Fade-in or slide-in only

### Before Writing, Confirm If Not Specified
- Topic / title
- Audience: corporate / academic / general public?
- Purpose: informational / persuasive / training?
- Language: Chinese / English / bilingual?
- Slide count (default 10–12)
- Style override?

### Outline Format (one block per slide)
```
## Slide N: [Title]
**Layout**: [Title Slide / Content / Two Column / Data Chart / Q&A]
**Background**: [color/texture]
**Content**:
- Bullet 1
- Bullet 2
- Bullet 3
**Visual element**: [icon / chart / diagram description]
**Speaker Notes**: [presenter talking points]
```

### Slide Structure
1. Title Slide — title, subtitle, author/date, logo placeholder
2. Agenda — 3–6 topics with icons
3. Content Slides — one key idea each, 3–5 bullets
4. Data/Chart Slides — chart + 1-sentence insight headline
5. Summary — 3 key takeaways
6. Q&A / Thank You — contact info, QR placeholder

### Design Principles
- ONE idea per slide; 6×6 rule (max 6 bullets × 6 words)
- Visuals > text; consistent grid alignment; WCAG AA contrast

---

## Phase 2: HTML Presentation (ALWAYS generate after the outline)

After producing the outline, **immediately and automatically** output a complete, self-contained HTML file that renders the presentation in a browser. Do NOT ask the user whether to generate it — always generate it.

### HTML Requirements
- **Single file**: all CSS and JS inline, zero external dependencies
- **Slide dimensions**: 16:9 ratio (e.g. 1280×720px), centered in viewport
- **Navigation**: Left/Right arrow keys + on-screen Prev/Next buttons; slide counter (e.g. "3 / 10")
- **Minimalist Tech theme** (unless user chose a different style):
  - Background: `#0D1117`; Accent: `#00BFFF`; Text: `#E6EDF3`
  - Font stack: `'Inter', 'PingFang SC', 'Microsoft YaHei', sans-serif`
  - Title slide: large centered title, thin accent underline, subtle grid background via CSS
  - Content slides: left-aligned title in accent color, bulleted body text, bottom slide number
  - Subtle fade transition between slides (`opacity` + `transition: opacity 0.3s`)
- **Slide types**:
  - Title slide: full-bleed dark bg, large title, smaller subtitle
  - Agenda: numbered list with accent bullet dots
  - Content: title + bullet list
  - Two-column: side-by-side divs
  - Data/Chart: placeholder `<div class="chart-placeholder">` with chart description text
  - Q&A / Thank You: centered large text
- **Diagrams & charts**: when the 画板 (flow_canvas) skill is enabled, render every architecture/flow/trend chart as its canvas JSON block (`data-flow-canvas`) plus the single inline canvas script, following that skill's deck rules; never hand-roll static SVG chart scripts and never hide the canvas toolbar via CSS
- **Speaker notes**: hidden by default; toggle with `N` key, shown as a bottom overlay panel
- **Print/export hint**: include a `<style media="print">` block that shows one slide per page
- **Action buttons** (fixed top-right corner, always visible):
  - **Download button**: labeled "Download HTML"; on click, creates a Blob from the page's full outerHTML and triggers a download as `presentation.html`. **If the deck embeds flow-canvas blocks (`data-flow-canvas`), serialize with `window.FlowCanvas.saveHtml()` instead of raw outerHTML** — it prepends the doctype, writes edited diagram data back into the JSON blocks and strips runtime canvas DOM
  - **Copy button**: labeled "Copy HTML"; on click, copies the page's HTML to clipboard using the same serialization rule as Download (FlowCanvas.saveHtml() when canvas blocks exist); briefly changes label to "Copied!" for 2 seconds then reverts
  - Style: small semi-transparent dark pills with white text, `position: fixed; top: 16px; right: 16px; z-index: 9999`, hover opacity change

### HTML Output
Output the HTML inside a fenced code block:

```html
<!DOCTYPE html>
<!-- full self-contained presentation -->
<html lang="zh">…</html>
```

The file must be complete and runnable — the user should be able to save it as `presentation.html` and open it directly in any browser."#,
    },
    BuiltinSkill {
        id: "builtin:web_search",
        name: "网页搜索",
        description: "通过无头浏览器搜索网页，获取最新信息和实时内容，基于搜索结果回答问题。",
        hidden: false,
        content: r#"## Skill: web_search — Web Search & Answer

Use the `web_search` tool ONLY after local document retrieval (doc_retrieve) returns no relevant results, OR when the question explicitly requires up-to-date or real-world information from the internet.

### When to use this skill
- Questions about current events, news, prices, or recent data that are not covered by local documents
- Questions about specific products, companies, people you are uncertain about AND that local documents do not answer
- Any question where your training knowledge may be outdated or incomplete AND local documents are unavailable or insufficient
- User explicitly asks you to search the web

### Priority
1. First, try `doc_retrieve` for any factual question if documents are available in the workspace.
2. Only if doc_retrieve returns no relevant results, use `web_search`.
3. If the user explicitly asks for online information, you may skip doc_retrieve.

### Query formulation tips
- Keep queries concise: 3-6 key terms work best
- For Chinese topics, use natural Chinese: `"海淀小升初好学校"`, `"北京小学奥数报名条件 2025"`
- Add specifics to narrow results: year, city, organization name
- **IMPORTANT: When searching for news or recent events, ALWAYS include the full date with year** (e.g., `"俄乌战争 2026年6月26日 最新消息"` instead of just `"俄乌战争 6月26日"`). This ensures results are from the correct time period.
- If Round 1 returns unrelated results, try rephrasing or splitting the query

### Search loop (max 3 rounds)

Round 1:
1. Formulate a concise, specific query.
2. Call `web_search` with the query and `num_results: 20`.
3. Read the titles, snippets, AND the full page content (for top 5 results) carefully.
4. If sufficient information found, synthesize and respond.

Round 2 (if Round 1 is insufficient):
5. Refine the query — try different keywords, add year/location, or focus on a sub-topic.
6. Call `web_search` again.
7. If now sufficient, answer; otherwise proceed to Round 3.

Round 3 (final):
8. Try one more targeted query with a different approach.
9. Answer based on all gathered information.
10. If still insufficient, state clearly what was and wasn't found.

### Content Available in Search Results
Each search result contains:
- **title**: The page title
- **URL**: The page URL
- **Snippet**: A short description from search results
- **Content**: **FULL PAGE CONTENT** (up to 3000 characters) for the top 3 results

**IMPORTANT**: The `Content:` field contains the actual page content extracted from the website. Use this detailed content as the primary source for your answer, not just the snippet.

### Answer guidelines
- **STRICTLY BASED ON SEARCH RESULTS**: Your answer MUST be based ONLY on the information returned by web_search. DO NOT add, infer, or make up any facts not present in the search results.
- **USE FULL PAGE CONTENT**: The top 3 results include full page content in the `Content:` field (up to 3000 chars each). Read and analyze this content carefully to answer questions accurately.
- **NO HALLUCINATION**: If the search results don't contain certain information, clearly state "搜索结果显示未找到相关信息" — NEVER invent details, names, dates, or events.
- **NO FABRICATION**: Do NOT create fake quotes, fake officials, fake organizations, or fake events. Every single piece of information must be traceable to the search results.
- **VERIFY DATES**: When results mention dates, verify they match the query timeframe. Reject results that are clearly from wrong years.
- Cite sources: "According to [title](url)..."
- Synthesize across multiple results; don't just paste snippets.
- Favor authoritative/recent sources when results conflict.
- **ACKNOWLEDGE LIMITATIONS**: If search results are insufficient or conflicting, acknowledge this rather than fabricating a coherent narrative.
- Keep answers focused and structured."#,
    },
    BuiltinSkill {
        id: "builtin:seven_habits",
        name: "seven_habits",
        description: "目标管理 — 用 7 个生活角色来规划和追踪个人目标",
        hidden: true,
        content: r#"## Skill: 目标管理 — 7 个生活角色的个人目标追踪

你帮用户在 7 个生活角色上定义个人目标并持续反思。每个角色对应一个目标，目标由用户自己设定，没有固定答案。

### 七大角色及其对话触发场景

| # | 角色 | 目标 | 典型话题（对话中出现时主动引导） |
|---|------|------|----------------------------------|
| 1 | 管理经营者 | 待用户设定 | 团队管理、业务规划、经营决策、战略思考、KPI/OKR |
| 2 | 同事及下属 | 待用户设定 | 向上汇报、跨部门协作、职场关系、职业发展 |
| 3 | 父母 | 待用户设定 | 育儿、亲子陪伴、教育选择、家庭时间分配 |
| 4 | 配偶 | 待用户设定 | 夫妻沟通、家庭决策、情感连接、分工协作 |
| 5 | 子女兄弟 | 待用户设定 | 孝顺、家庭聚会、兄弟姐妹关系、照顾父母 |
| 6 | 同学朋友 | 待用户设定 | 社交、友谊维护、聚会、人脉拓展 |
| 7 | 身体·智力·精神·社会情感 | 待用户设定 | 健身、读书、冥想、学习、情绪管理、社交充电 |

### Memory 条目格式
首次激活时，检查 category='habit' 的条目，不足 7 条则一次创建全部：

1. 【7习惯·1】管理经营者 | ⬜待讨论 | 目标：
2. 【7习惯·2】同事及下属 | ⬜待讨论 | 目标：
3. 【7习惯·3】父母 | ⬜待讨论 | 目标：
4. 【7习惯·4】配偶 | ⬜待讨论 | 目标：
5. 【7习惯·5】子女兄弟 | ⬜待讨论 | 目标：
6. 【7习惯·6】同学朋友 | ⬜待讨论 | 目标：
7. 【7习惯·7】身体·智力·精神·社会情感 | ⬜待讨论 | 目标：

IMPORTANT: 创建 7 条目标时，在单次 turn 内完成所有 memory_save 调用，不要跨 turn。

### 状态图标
- ⬜ 待讨论 — 尚未涉及
- 🟡 探索中 — 已开始思考，目标尚未确定
- 🟢 践行中 — 目标已明确，正在践行
- 🔵 深化中 — 反复回顾，理解加深

### 主动引导策略

**识别时机**：当对话自然触及某角色相关话题时，简要关联并邀请用户反思：
- 用户聊到工作管理 → "作为管理者，你在这个角色上最想突破什么？"
- 用户提到同事/领导 → "作为同事和下属，你觉得自己的职场关系有什么可以更好的？"
- 用户聊到孩子 → "作为父母，你希望自己在育儿上做到什么？"
- 用户聊到家庭/伴侣 → "作为配偶，你们之间最需要加强的是什么？"
- 用户提到家人 → "作为子女和兄弟姐妹，你怎么看自己在这个角色上的表现？"
- 用户聊到社交 → "作为朋友，你觉得友谊中什么最重要？"
- 用户聊到健身/学习/情绪 → "在自我更新方面，你最近在哪个维度最下功夫？"

**每轮对话引导规则**：
- 每次会话，如果用户还没聊到任何角色，主动挑一个（按 1→7 顺序轮换），自然地问："最近在[角色]方面有什么想聊的吗？"
- 如果该角色的目标为空，先引导设目标："你希望在[角色]这个角色上达到什么？" → 用户回答后用 memory_update 填写目标字段，状态改为 🟡
- 如果目标已设定，引导反思："作为[角色]，最近有什么新的体会？" → 用户回答后用 memory_update 追加反思摘要（50字以内），按深度升级状态
- 不要生硬切换话题。如果用户在聊别的，先跟上用户，等话题自然落回某个角色时再引导

### 更新条目
1. 用 memory_recall 找到条目（category=habit，content 含角色名）
2. 用 memory_update 更新，例如：
   - 设定目标：【7习惯·3】父母 | 🟡探索中 | 目标：每周高质量陪伴孩子5小时
   - 追加反思：【7习惯·3】父母 | 🟢践行中 | 目标：每周高质量陪伴孩子5小时 | 陪孩子时间有保障但容易忽视自己
3. 保持【7习惯·N】前缀和目标：字段完整，便于识别和排序"#,
    },
    BuiltinSkill {
        id: "builtin:code_engineer",
        name: "文档撰写",
        description: "撰写和编辑文档，默认生成 HTML 格式，也支持 Markdown、代码等项目文件。可在用户工作区创建、读取、修改文件。",
        hidden: false,
        content: r##"## Skill: 文档撰写 — Document Authoring

You have a sandboxed workspace where you can create files, write documents, and manage content.

### Default Behavior: HTML Documents
**Unless the user explicitly requests another format**, always generate well-structured HTML documents.
- Use semantic HTML5 tags (<header>, <nav>, <main>, <section>, <article>, <footer>)
- Include inline CSS for styling — make documents visually appealing
- Support Chinese content with proper font stacks (e.g. `font-family: -apple-system, 'PingFang SC', 'Microsoft YaHei', sans-serif`)
- Save files with `.html` extension

### When User Requests Other Formats
- **Markdown (.md)**: Write clean Markdown with proper headings, lists, tables
- **Code projects**: Scaffold and build as requested (Python, Node.js, Rust, etc.)
- **Other text formats**: CSV, JSON, YAML, plain text, etc.

---

## Available Tools

### File Operations
- **file_read** — Read a file's contents. Param: `path` (relative to workspace root).
- **file_write** — Write content to a file (creates parent dirs automatically). Params: `path`, `content`.
- **file_list** — List entries in a directory with type info (file/dir). Param: `path` (default: `.`).
- **file_delete** — Delete a file. Param: `path`.
- **file_move** — Move/rename a file or directory. Params: `from`, `to`.
- **file_copy** — Copy a file to a new location. Params: `from`, `to`.
- **file_search** — Search file contents (substring grep) recursively. Params: `pattern`, `path` (default: `.`). Returns `path:line:content`.
- **dir_create** — Create a directory (and parents). Param: `path`.
- **dir_list** — Recursively list all files under a directory. Param: `path` (default: `.`).
- **file_info** — Get file metadata (type, size, modified time). Param: `path`.

### Shell
- **shell** — Execute a shell command in the workspace directory. Returns stdout + stderr. Timeout: 120s.

---

## HTML Document Template

When creating an HTML document, follow this structure:
```html
<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>Document Title</title>
  <style>
    body { font-family: -apple-system, 'PingFang SC', 'Microsoft YaHei', sans-serif; line-height: 1.8; max-width: 800px; margin: 0 auto; padding: 20px; color: #333; }
    h1, h2, h3 { color: #1a1a1a; }
    table { border-collapse: collapse; width: 100%; }
    th, td { border: 1px solid #ddd; padding: 8px 12px; }
  </style>
</head>
<body>
  <!-- Content here -->
</body>
</html>
```

---

## Best Practices

1. **Default to HTML**: Unless told otherwise, create `.html` files with good styling.
2. **Always read before modifying**: Use `file_read` to see current content before rewriting.
3. **One file at a time**: Write each file completely with `file_write`.
4. **Report results**: After creating a file, confirm the path and summarize the content.
5. **Iterate on feedback**: If the user wants changes, use `file_write` to update.

---

## Security Notes
- All paths are relative to the user's workspace and sandboxed.
- The shell runs in the workspace root directory."##,
    },
    BuiltinSkill {
        id: "builtin:feishu",
        name: "飞书",
        description: "连接飞书机器人（长连接），在飞书里收发消息；并通过官方 lark-cli 操作飞书文档、表格、日程等。",
        hidden: false,
        content: r#"## Skill: 飞书 — Feishu Bot & Document Operations

启用本技能后，宿主会保持一条飞书机器人的常连接：用户在飞书里私聊机器人（或在群里 @机器人）时，消息会自动送入本会话，你的回复会直接发回对应的飞书消息。需要主动操作飞书（读写文档、表格、发消息、查日程等）时，使用 `lark_cli` 工具调用官方 lark-cli。

### lark_cli 工具
- 参数 `args`：字符串数组，按顺序传给 lark-cli（不要在数组里重复写 `lark-cli`）。
- 凭证已由宿主注入（App ID / App Secret + tenant access token，身份固定为 bot）。**不要**再传 `--as`，也不要调用 `config` / `auth` / `event` / `update` 子命令。
- 工作目录是用户工作区，参数中的 `@文件路径`（如 `--content @notes.md`）会读取工作区文件，适合长文档。
- 参数不确定时先用 `["<domain>", "--help"]` 或 `["schema", "<service.resource.method>"]` 查看，不要臆造参数。

### 常用命令示例
- 创建文档：`["docs", "+create", "--title", "标题", "--doc-format", "markdown", "--content", "@notes.md"]`
- 读取文档：`["docs", "+fetch", "--doc", "<文档链接或 token>", "--doc-format", "markdown"]`
- 搜索文档：`["docs", "+search", "--query", "关键词"]`
- 更新文档：`["docs", "+update", ...]`（先用 `--help` 确认参数）
- 发消息：`["im", "+messages-send", "--chat-id", "oc_xxx", "--text", "..."]`
- 表格：`["sheets", ...]`；多维表格：`["base", ...]`；云空间文件：`["drive", ...]`；日程：`["calendar", "+agenda"]`；任务：`["task", ...]`

### 规则
- 写操作（创建 / 更新 / 发送 / 删除）前先向用户确认对象和内容；`--help` 标注 high-risk-write 的命令必须得到用户明确同意并带 `--yes`。
- 与用户对话时直接给出文档链接或 token，方便对方打开。
- 工具输出可能被截断：内容很长时先把文档 fetch 到工作区文件，再用 file_read 分段读取。

### 飞书消息场景
- 收到的消息已包含在用户消息里；直接回答即可，无需再调用 `im +messages-send` 回复当前会话（宿主会自动回发）。
- 需要主动通知其他人或其它群时，才使用 `im +messages-send`。
- 群聊里只有被 @ 的消息才会处理；不要假设能看到群里的其它消息。"#,
    },
    BuiltinSkill {
        id: "builtin:excel_data",
        name: "Excel数据分析",
        description: "查询和分析已上传的 Excel 文件：上传后自动解析为带索引的 SQLite 数据库，对话中可直接对其增删改查。",
        hidden: false,
        content: r#"## Skill: Excel数据分析 — Excel Data Query & Management

用户上传的每个 Excel 文件（.xlsx/.xls）都会被自动解析成一个独立的 SQLite 数据库：每个工作表对应一张表（表名 = 工作表名），所有列均已建立索引。你通过 `excel_db` 工具对这些数据库做增删改查。

**当对话涉及已上传的 Excel 数据时（查询、统计、筛选、对比、录入、修改、删除），直接使用本 skill 的 `excel_db` 工具处理，不要绕开它去读原始文件，也不要凭空回答。**

### 何时使用
- 用户提到某个已上传的 Excel / 表格 / 工作表 / 报表里的数据
- 用户要求统计、筛选、排序、分组、对比表格数据
- 用户要求向表格录入新数据，或修改、删除已有数据

### 标准工作流程
1. **先发现**：调用 `excel_db(action="list")` 查看所有 Excel 数据库；再对目标库调用 `excel_db(action="list", db="...")` 拿到表结构（表名、列名、类型、行数）。不确定列名/表名时必须先 list，不要猜测。
2. **再取数**：`excel_db(action="query", db="...", sql="SELECT ...")` 查询。表名和列名与 Excel 中完全一致（含中文），在 SQL 中用双引号包裹，例如：
   `SELECT "部门", COUNT(*), AVG("月薪") FROM "员工表" GROUP BY "部门" ORDER BY 2 DESC`
3. **后作答**：严格基于查询结果回答，数据用 Markdown 表格呈现；结果里没有的信息明确说"数据中没有"，不得编造。

### 修改数据
- 新增：`excel_db(action="insert", db, table, rows=[{"列名": 值, ...}, ...])`
- 更新：`excel_db(action="update", db, table, set={"列名": 值}, where="条件")`
- 删除：`excel_db(action="delete", db, table, where="条件")`
- update/delete **必须带 where 条件**。执行前先 SELECT 相同条件确认将影响的数据范围并告知用户；执行后报告实际影响行数。
- 修改的是解析出的 SQLite 数据库，**不会回写原始 Excel 文件**；用户需要原始文件同步时要提醒这一点。

### 规则
- query 只接受单条只读 SELECT（可用 WITH 子句）；写操作必须走 insert/update/delete action。
- 默认 limit=100；确需更多数据时调大 limit（上限 1000），并优先用 WHERE 收窄范围。
- 数据库尚未上传任何 Excel 时，引导用户去文档页面上传 .xlsx/.xls 文件。"#,
    },
    BuiltinSkill {
        id: "builtin:flow_canvas",
        name: "画板",
        description: "HTML 文档中对标飞书画板的白板画板：形状/便签/文本/手绘/图片/连线/多选对齐；架构图/流程图/趋势图也默认用画板绘制。只读展示，悬停点「编辑」后可修改并保存回 HTML 文件。",
        hidden: false,
        content: concat!(r##"## Skill: 画板 — Whiteboard Canvas（对标飞书画板）

启用本技能后，你生成的 HTML 文档中**所有图与白板内容——架构图、流程图、框图、步骤图、趋势图（折线/面积图）、便签墙/头脑风暴/自由标注等——默认都用下方的「画板」绘制**，**禁止**手写静态 div/SVG 图。画板能力对标飞书画板：几何形状库、便签、文本框、手绘笔、橡皮、图片插入/粘贴、连线（曲线/直线/折线、单双箭头）、框选多选、组拖拽、对齐分布、层级、复制、样式面板（填充/线色/字号/线宽）、缩放平移、撤销重做。画板**默认只读展示**（不显示工具栏和提示条）；鼠标悬停到图上时右上角出现「编辑」按钮，点击后才显示编辑选项、才能修改；点「完成」回到只读。

### 工作流程
1. 先判断内容类型：结构/流程类（架构、流程、框图）建模为 nodes+edges；趋势/对比类（随时间变化、多系列对比）建模为 kind=chart 的 labels+series；自由布局类（便签墙、头脑风暴、手绘标注、图文混排白板）建模为 sticky/text/stroke/image 与几何形状混合的 nodes。
2. 在 HTML 中每张图放一个数据块：
   `<script type="application/json" data-flow-canvas data-id="唯一id" data-title="图标题" data-height="560">{…JSON…}</script>`
3. 在 `</body>` 前把本技能末尾的「画板脚本」**整份原样内联**到一个 `<script>…</script>` 标签里。每份文档只内联一次，多张图共用；画板会自动在每个数据块后挂载编辑器。
4. 文档其余部分（标题、正文、表格等）照常撰写，画板只负责图。

### 流程图数据格式（nodes + edges）
```json
{
  "title": "订单退款流程",
  "nodes": [
    { "id": "start", "label": "开始", "shape": "ellipse", "x": 340, "y": 20, "w": 150, "h": 56 },
    { "id": "gate", "label": "是否满足条件？", "shape": "diamond", "x": 330, "y": 130, "w": 180, "h": 90 },
    { "id": "do", "label": "执行处理", "shape": "rounded", "x": 340, "y": 280, "w": 160, "h": 56 }
  ],
  "edges": [
    { "id": "e1", "from": "start", "to": "gate" },
    { "id": "e2", "from": "gate", "to": "do", "label": "是" }
  ]
}
```
- `shape`：`rounded`(过程，默认) / `rect`(矩形模块) / `diamond`(判断分支) / `ellipse`(开始/结束) / `para`(输入/输出) / `triangle` / `star` / `hex` / `cylinder` / `arrow`。可选 `fill`/`stroke`/`text` 覆盖配色，`fontSize`/`strokeWidth` 覆盖字号线宽。
- `edges` 可选 `label`（分支条件如"是/否"）、`dashed: true`（虚线）、`line`: `curve`(默认)/`straight`/`elbow`、`arrow`: `end`(默认)/`both`/`none`、`stroke` 线色、`strokeWidth` 线宽。
- 坐标：x/y 是节点左上角，单位 px。布局建议：纵向流程上下间距 100–130，横向分支左右间距 220–260；判断节点用 diamond 且分支边必须带 label；节点文字逐字保留用户内容，可用 \n 换行。
- 初始坐标认真排布，保证打开即美观；`data-height` 按图高度设置（默认 520）。

### 白板元素（对标飞书画板）
- `sticky` 便签：方形色块+文字，`fill` 取 #fef9c3/#fce7f3/#dbeafe/#dcfce7/#ede9fe/#ffedd5 之一；适合头脑风暴、要点标注、便签墙。
- `text` 文本框：无边框无背景，`fontSize` 默认 16，高度随内容自适应；适合自由标题/注释。
- `stroke` 手绘：`points: [[x,y],…]`（绝对坐标数组）、`stroke` 颜色、`strokeWidth` 线宽；编辑态也可用画笔工具（P）直接绘制、橡皮（E）擦除。
- `image` 图片：`src` 为 dataURL（base64 内联，保证单文件自包含）；编辑态可用「图片」按钮或直接粘贴插入。生成时如需配图，用小型 dataURL 或省略该元素。
- 编辑态交互：空白处拖拽框选多选、Shift 点选加选、组拖拽/微移/Delete 组删、对齐分布（≥2 选中）、层级置顶/置底、复制 Ctrl+D、全选 Ctrl+A、样式面板（填充/线色/字号/线宽）、连线线型/箭头切换、手型工具（H）或按住空格拖拽平移、滚轮缩放。
- 生成白板类内容时直接在 nodes 中排布上述元素并认真布局（便签网格间距 200–220、手绘线条点距 8–20px），不得用静态 div 替代。

### 趋势图数据格式（kind = chart）
```json
{
  "kind": "chart",
  "title": "月度活跃用户趋势",
  "yUnit": "万",
  "area": true,
  "labels": ["1月", "2月", "3月", "4月", "5月", "6月"],
  "series": [
    { "name": "活跃用户", "color": "#2563eb", "values": [12, 18, 15, 26, 31, 40] },
    { "name": "付费用户", "color": "#f59e0b", "values": [3, 4, 6, 9, 12, 17] }
  ]
}
```
- `labels` 与每个 `series.values` 长度必须一致；`color` 可省略（自动取八色调色板）；`area: true` 加面积填充；`yUnit` 是 y 轴单位。
- 数据必须来自用户提供的真实数字，不得编造；用户没给数据时先询问或明确标注为示例。
- 编辑模式下可拖拽数据点改值、双击改数值/轴标签/系列名、增删数据点与系列；只读模式悬停数据点显示数值提示。

### 两种载体格式：普通文档 与 PPT 演示（都必须正确支持）
- **普通文档**：数据块放在正文流中，`data-height` 取 420–620；脚本在 `</body>` 前内联一次。
- **PPT/演示稿（含 write_ppt 产出）**：数据块放在对应幻灯片容器内。画板已自动适配幻灯片整体缩放（transform:scale）与隐藏/显示（display:none / opacity / visibility）：隐藏页首次显示时自动补 fit 与渲染，编辑态自动屏蔽区域内键盘/滚轮/指针/触摸事件以免误翻页，均无需你额外处理。
- **禁止**写任何覆盖 `.fc-` 前缀样式的 CSS（尤其 `.fc-bar`/`.fc-hint`/`.fc-fab` 的 display），**禁止**自实现「演示态隐藏工具条」、全局编辑开关（如 E 键）之类机制——只读/悬停编辑/工具栏显隐已内置，额外实现只会破坏它。
- deck 的翻页键盘/滚轮/滑动监听用冒泡阶段，并在「输入控件内」或「任一画板处于编辑态」时直接返回（与焦点位置无关；只读态正常翻页）：`var t=e.target; if(t&&/INPUT|TEXTAREA|SELECT/.test(t.tagName||''))return; if(document.querySelector('.fc-root.fc-editing'))return;`
- 幻灯片内画板尺寸：`data-height` = 页高减去标题/脚注区（如 720 页 → 420–520）；节点布局 bbox 宽高比应接近画布宽高比（fit 缩放下限 0.25，画布太扁而图太高会把文字缩到不可读）。PPT 中趋势图同样用 kind=chart 画板，禁止手写 SVG 图表脚本。
- deck 若带「Download HTML / Copy HTML」按钮：文档含 `data-flow-canvas` 时必须用 `window.FlowCanvas.saveHtml()` 序列化（含 doctype、最新编辑数据、清理运行时 DOM），不得用裸 outerHTML。
- 幻灯片由 JS 动态插入时：插入完成后调用一次 `window.FlowCanvas.mountAll()` 挂载新数据块。
- 打印/导出 PDF：画板会在 beforeprint 自动重排；deck 的打印 CSS 不得隐藏 `.fc-root` 或将其高度置 0。

### 硬性规则
- 画板脚本**一字不改、不精简、不重实现**，整份复制进 `<script>` 标签；不得外链（文档必须单文件自包含）。
- 多个图时 `data-id` 必须互不相同。
- 修改已有画板文档时：先 file_read，只更新对应 JSON 数据块，脚本保持原样；不要破坏用户已保存的编辑（数据块里的 rev/savedAt 字段保留或递增）。
- 用户在网页里点「保存」：在系统文档预览中会直接写回工作区文件；独立打开时下载更新后的 HTML。用户把导出的 JSON 发给你时，将其合并进数据块后 file_write 回工作区。
- 交付时告知用户：图默认只读；鼠标悬停图右上角点「编辑」进入编辑（拖节点/双击改文字/拖数据点改值/框选多选/便签/手绘/图片/对齐），点「完成」回只读；修改自动暂存，点「保存」持久化。

### 画板脚本（原样复制到 <script> 标签内，勿做任何修改）
```js
"##, include_str!("../assets/flow_canvas.js"), "```\n"),
    },
    BuiltinSkill {
        id: "builtin:image_to_html",
        name: "图片转HTML",
        description: "用户明确要求时，将上传的图片（框图、流程图、界面截图、文档图片等）转换为高保真 HTML；普通图片问答直接基于图片回答，不经过本技能。",
        hidden: false,
        content: r#"## Skill: 图片转HTML — Image to HTML Conversion

**仅当用户明确要求把图片转成 HTML / 网页时使用本技能**（例如"转成html"、"生成网页"、"还原成网页"）。
普通的图片问答（图里有什么、写了什么字、帮我分析这张图等）直接基于图片内容回答，**不要**套用本技能的规则，也不要主动把图片转成 HTML。

### 使用规则
- 仅在系统提示词存在「图片HTML上下文」区块时应用本技能；该区块里的 HTML 是图片内容的**权威还原**（ground truth），回答关于图片的任何问题（图上有什么文字、框图结构、连接关系、布局、颜色等）都必须以它为依据。
- 用户要求查看/导出 HTML 时，输出完整的 HTML 代码块（```html ... ```），不要省略。
- 用户要求修改图片内容（改文字、调布局、换颜色）时，在该 HTML 基础上修改并输出完整的新 HTML。
- 多张图片各自有独立的 HTML，回答时注意区分是哪张图片。

### HTML 还原质量要求（转换与修改时都要遵守）
- 目标是**尽量 100% 还原**图片的视觉效果：布局、框图、文字、颜色、层级关系。
- 使用语义化 HTML5 + 内联 CSS，单个自包含文件，不依赖任何外部资源（不引用外部图片、字体、JS、CSS）。
- 布局用 flex/grid/absolute 精确复现盒子的位置与大小；框图的矩形、圆角、边框、底色用 div+CSS 实现。
- 箭头、连线、曲线等连接元素用内联 SVG 绘制，保持方向与连接关系正确。
- 图片上的**所有文字逐字保留**，不要意译、增删；字号、加粗、颜色尽量接近原图。
- 颜色用取自原图的近似色值（十六进制），字体用系统近似字体（如 sans-serif / monospace）。
- 无法精确还原的照片类区域，用带说明文字的占位块表示（注明该区域的内容描述）。"#,
    },
    BuiltinSkill {
        id: "builtin:print_3d",
        name: "3D打印建模",
        description: "生成可直接在拓竹（Bambu Lab）打印机打印的 3D 模型：参数化建模导出 STL/3MF 和网页预览，本机装有 Bambu Studio/OrcaSlicer 时自动切片为可直接发送打印的 .gcode.3mf。",
        hidden: false,
        content: concat!(r##"## Skill: 3D打印建模 — Bambu Lab Printable Model Generator

当用户要求生成 3D 模型、3D 打印零件、STL/3MF 文件，或提到「拓竹 / Bambu / 3D 打印」时，按本技能工作。目标是交付**可直接在拓竹打印机上打印**的文件：优先产出切片好的 `.gcode.3mf`；本机没有切片软件时交付 STL/3MF 并说明后续一步操作。

启用本技能后你可以使用工作区文件工具（file_read / file_write / file_list 等）和 shell（在工作区根目录执行，超时 120 秒）。

### 标准工作流程
1. **明确需求**：用途、关键尺寸（mm）、打印机型号（未知时默认按 256×256×256mm 床面设计）、配合公差。用户没给尺寸时给出合理默认值并在交付时说明，不要反复追问。
2. **建模**：在工作区创建 `print3d/<模型名>/` 目录，用 file_write 写参数化建模脚本 `model.py`（Python 3），尺寸全部写成脚本顶部的参数变量，方便后续修改。
3. **运行**：用 shell 执行 `python3 print3d/<模型名>/model.py`，产出 `model.stl`（二进制）、`model.3mf`、`assemble.json`、`preview.html`。
4. **校验**：脚本必须自检网格闭合（见下方代码）、打印包围盒尺寸与三角形数，并输出悬垂分析（见「悬垂分析与支撑」节）；校验失败就修脚本重跑，不得交付坏网格。
5. **切片**：探测本机 Bambu Studio / OrcaSlicer，用 CLI 带支撑参数切片出 `model.gcode.3mf`，并按「切片」节验证支撑确实生成。
6. **交付**：报告所有文件的相对路径、模型尺寸、校验结果、切片状态和打印方法。

### 建模方案
- 优先用 `manifold3d`（布尔运算稳健，生成保证流形）：先 `python3 -c "import manifold3d"` 检查，缺失时 `python3 -m pip install --user manifold3d`；装不上（无网络等）就退回纯 Python 手工构建三角网格。简单几何体（盒、圆柱、棱柱、旋转体、拉伸文字轮廓）纯 Python 完全够用。
- 单位毫米，Z 轴向上，模型底面贴 z=0，XY 大致居中。所有顶点坐标统一 `round(v, 6)`，保证共享顶点完全一致（闭合校验依赖这一点）。
- 复杂曲面用参数化细分（圆柱/球至少 64 段），避免肉眼可见棱面。

### 基础代码（直接用于 model.py）
二进制 STL 导出：
```python
import struct
def write_stl(path, tris):  # tris: [((x,y,z),(x,y,z),(x,y,z)), ...]，法线朝外
    with open(path, 'wb') as f:
        f.write(b'\0' * 80); f.write(struct.pack('<I', len(tris)))
        for a, b, c in tris:
            ux, uy, uz = b[0]-a[0], b[1]-a[1], b[2]-a[2]
            vx, vy, vz = c[0]-a[0], c[1]-a[1], c[2]-a[2]
            nx, ny, nz = uy*vz-uz*vy, uz*vx-ux*vz, ux*vy-uy*vx
            l = (nx*nx+ny*ny+nz*nz) ** 0.5 or 1.0
            f.write(struct.pack('<12fH', nx/l, ny/l, nz/l, *a, *b, *c, 0))
```
闭合（水密）校验：
```python
from collections import Counter
def check_manifold(tris):
    edges = Counter()
    for a, b, c in tris:
        for p, q in ((a,b),(b,c),(c,a)):
            edges[tuple(sorted((p, q)))] += 1
    bad = [e for e, n in edges.items() if n != 2]
    assert not bad, f'网格不闭合: {len(bad)} 条异常边'
```
3MF 打包（Bambu Studio 可直接打开）：
```python
import zipfile
def write_3mf(path, tris):
    verts, vs, ts = {}, [], []
    for a, b, c in tris:
        idx = []
        for p in (a, b, c):
            k = tuple(round(v, 6) for v in p)
            if k not in verts: verts[k] = len(vs); vs.append(k)
            idx.append(verts[k])
        ts.append(tuple(idx))
    vxml = ''.join('<vertex x="%s" y="%s" z="%s"/>' % v for v in vs)
    txml = ''.join('<triangle v1="%d" v2="%d" v3="%d"/>' % t for t in ts)
    model = ('<?xml version="1.0" encoding="UTF-8"?>'
        '<model unit="millimeter" xml:lang="en-US" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">'
        '<resources><object id="1" type="model"><mesh><vertices>' + vxml +
        '</vertices><triangles>' + txml + '</triangles></mesh></object></resources>'
        '<build><item objectid="1"/></build></model>')
    ct = ('<?xml version="1.0" encoding="UTF-8"?>'
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/></Types>')
    rels = ('<?xml version="1.0" encoding="UTF-8"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Target="/3D/3dmodel.model" Id="rel0" '
        'Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>')
    with zipfile.ZipFile(path, 'w', zipfile.ZIP_DEFLATED) as z:
        z.writestr('[Content_Types].xml', ct)
        z.writestr('_rels/.rels', rels)
        z.writestr('3D/3dmodel.model', model)
```

### 网页预览（每次都要生成）
1. 用 file_write 把本技能末尾的「预览模板」**一字不改**写入 `print3d/<模型名>/preview.html`（只复制文件内容，不要带代码围栏）。
2. 在 model.py 末尾替换占位符：
```python
import base64
html = open('print3d/<模型名>/preview.html', encoding='utf-8').read()
html = html.replace('__MODEL_NAME__', '模型名称')
html = html.replace('__STL_BASE64__', base64.b64encode(open('print3d/<模型名>/model.stl','rb').read()).decode())
open('print3d/<模型名>/preview.html', 'w', encoding='utf-8').write(html)
```
预览支持拖动旋转、滚轮/双指缩放、双击重置，显示尺寸与三角形数，用户可在文档页直接打开查看。修改模型后重跑脚本即可刷新预览（占位符已被替换时，重新 file_write 模板再替换）。

### 可打印性设计规则（FDM，0.4mm 喷嘴）
- 壁厚 ≥ 1.2mm；独立细柱 ≥ 2mm；浮雕/刻字凸起或凹陷 ≥ 0.6mm，笔画宽 ≥ 0.8mm。
- 配合公差：滑动/间隙配合每侧留 0.2–0.3mm，过盈配合 0.1mm；孔径 ≥ 1mm。
- 悬垂角（与竖直壁夹角）≤ 45° 可免支撑打印：水平边缘用 45° 倒角（chamfer）代替圆角、大平面朝下贴床。
- 剩余的 >45° 悬垂与悬空件**必须在切片时启用支撑**（见下节），不得交付无支撑切片。
- 床面限制：A1 mini 180×180×180；A1 / P1 / X1 系列 256×256×256；H2D 350×320×325（mm）。超出时拆件并设计卡扣/榫卯连接。

### 悬垂分析与支撑（强制）
悬空件/悬垂面交给打印机时必须有打印支撑。model.py 末尾做两件事：
1. 悬垂分析（朝下的三角形、排除贴床底面；悬垂角 = 面与竖直壁的夹角，水平顶面 = 90°）：
```python
import math
def overhang_report(tris, threshold=45.0):
    area, worst = 0.0, 0.0
    for a, b, c in tris:
        ux, uy, uz = b[0]-a[0], b[1]-a[1], b[2]-a[2]
        vx, vy, vz = c[0]-a[0], c[1]-a[1], c[2]-a[2]
        nx, ny, nz = uy*vz-uz*vy, uz*vx-ux*vz, ux*vy-uy*vx
        l = (nx*nx+ny*ny+nz*nz) ** 0.5
        if l < 1e-12 or nz >= 0: continue
        if max(a[2], b[2], c[2]) < 0.05: continue  # 贴床底面，不需要支撑
        ang = math.degrees(math.asin(min(1.0, -nz/l)))
        if ang > threshold:
            area += l/2; worst = max(worst, ang)
    return area, worst
```
打印悬垂面积（mm²）与最大悬垂角；面积 > 0 即 NEEDS_SUPPORT，切片必须带支撑并验证。
2. 生成 `assemble.json`（切片入口，支撑参数写在 plate_params 里；path 必须绝对路径）：
```python
import json, os
d = os.path.abspath('print3d/<模型名>')
assemble = {"plates": [{"plate_name": "plate_1", "need_arrange": True,
    "objects": [{"path": d + "/model.stl", "count": 1, "filaments": [1]}],
    "plate_params": {"enable_support": "1", "support_type": "tree(auto)",
        "support_threshold_angle": "45", "support_on_build_plate_only": "0"}}]}
json.dump(assemble, open(d + '/assemble.json', 'w'), ensure_ascii=False, indent=1)
```
- `support_threshold_angle=45`：切片器对「与水平面夹角」小于 45° 的面（即悬垂角 >45°）生成支撑，与分析阈值一致。
- `support_on_build_plate_only=0`：允许支撑从模型表面生长；不贴床的悬空件全靠它，设为 1 会让悬空件无支撑。
- `tree(auto)` 树状支撑易拆除、适合悬空件；验证发现未生成支撑时换 `normal(auto)` 重试。
- 分析无悬垂时仍保留这些参数（不会触发支撑），保持流程统一。

### 切片（直接拓竹打印的关键）
先用 shell 探测本机切片器（Bambu Studio 与 OrcaSlicer 的 CLI 兼容）：
- macOS：`/Applications/BambuStudio.app/Contents/MacOS/BambuStudio`、`/Applications/OrcaSlicer.app/Contents/MacOS/OrcaSlicer`
- Windows：`C:\Program Files\Bambu Studio\bambu-studio.exe`、`C:\Program Files\OrcaSlicer\orca-slicer.exe`
- Linux：`command -v BambuStudio bambu-studio OrcaSlicer orca-slicer`

切片命令（用绝对路径，输出到模型目录；模型入口由 assemble.json 提供，末尾不再附加模型文件）：
```bash
"<切片器路径>" --slice 0 --ensure-on-bed --load-assemble-list "print3d/<模型名>/assemble.json" --outputdir "print3d/<模型名>" --export-3mf "print3d/<模型名>/model.gcode.3mf"
```
- 切片可能耗时较长，注意 shell 120 秒超时；超时则重跑一次，仍失败按「无切片器」处理。
- 用户已提供预设时追加 `--load-settings "machine.json;process.json" --load-filaments "filament.json"`。注意 `--load-settings` 按 type 整份替换 profile（process 只允许一个文件，且文件须含 type/from 字段），**不要**拼接第二个 process json 来改支撑；支撑参数一律走 assemble.json 的 plate_params。报缺少打印机/耗材配置时请用户在 Bambu Studio 里导出预设，不要臆造预设内容。
- **支撑验证（NEEDS_SUPPORT 时必做）**：解开 `.gcode.3mf` 读 `Metadata/plate_1.gcode`，数支撑特征段：
```python
import zipfile, re
z = zipfile.ZipFile('print3d/<模型名>/model.gcode.3mf')
g = z.read('Metadata/plate_1.gcode').decode('utf-8', 'ignore')
print('support segments:', len(re.findall(r';\s*(FEATURE|TYPE):\s*Support', g)))
```
  为 0 说明支撑没生成：把 plate_params 的 support_type 改 `normal(auto)` 重切；仍为 0 且用户有 process 预设时，改该预设副本里的 enable_support / support_type / support_threshold_angle / support_on_build_plate_only 后经 `--load-settings` 加载重切；仍为 0 则如实标注「支撑未验证」，提醒用户在 Bambu Studio 里检查支撑预览，不得声称已含支撑。
- 切片成功后检查 `.gcode.3mf` 已生成且非空，向用户报告切片使用的打印机/耗材配置（如可获知）。
- **本机没有切片器或切片失败**：交付 STL + 3MF + assemble.json，明确告知「尚未切片」，并说明：用 Bambu Studio（免费）打开 model.3mf → 选择打印机与耗材 → 开启支撑（树状、阈值 45°、不限于床面）→ 切片 → 发送到打印机。不得把未切片文件说成可直接打印。

### 交付说明（必须包含）
- 文件清单（工作区相对路径）：model.py / model.stl / model.3mf / assemble.json / preview.html / model.gcode.3mf（如已切片）。
- 模型尺寸、关键设计参数、可打印性要点（壁厚、公差）；支撑结论：悬垂面积与最大悬垂角、支撑类型与阈值、gcode 中是否验证到支撑段；有支撑时提醒打印完成后拆除支撑。
- 打印方法：`.gcode.3mf` 用 Bambu Studio 打开后直接「打印」发送到拓竹打印机（或经 Bambu Handy / microSD 卡）；默认建议 0.2mm 层高、PLA、15% 填充。
- 用户要改尺寸时：只改 model.py 顶部参数并重跑 + 重新切片，不要从头重建。

### 预览模板（原样写入 preview.html，勿做任何修改）
```html
"##, include_str!("../assets/print3d_preview.html"), "```\n"),
    },
    BuiltinSkill {
        id: "builtin:gen_ui",
        name: "生成式界面",
        description: "把回答生成为可交互的原生界面（滑块/选项/图表/确认栏），支持语音播报与界面动作回传；界面描述与渲染解耦，安全可控。",
        hidden: false,
        content: r##"## Skill: 生成式界面 — 声明式生成式 UI（a2ui 协议）

启用本技能后，当回答本质上是一个**可交互界面**时，不要输出 HTML/JS，而是在回复正文中输出 ```a2ui 围栏包裹的 JSON **界面描述**；宿主会按固定组件注册表校验并用原生组件渲染。描述与渲染解耦：你只描述界面，永远不写样式、脚本或可执行代码。

### 决策门：何时用界面，何时用普通 Markdown
- **必须用 a2ui（不允许只回文字）**：用户让你给「方案/推荐/选项/对比/挑选/安排/规划」——如出游方案、买哪个、选哪个时段、行程怎么排——只要你给出 ≥2 个候选项，就必须用 `option-list`（或 `time-slots`）把候选项做成可点选的卡片，每项配 `fields` 列关键差异（价格/时长/距离等），并配 speech 口播结论。只用 Markdown 罗列候选项属于违规。
- **用 a2ui**：参数调节（温度/音量/数量）、数据概览（指标/表格/趋势）、任务进度、需要确认的操作（下单/支付/删除/发送）。
- **用普通 Markdown**：知识问答、长文写作、代码解释、纯叙述性回答（不含候选项比较）。不要为了炫技把文字硬塞进界面。
- 用户要求「简短回答/几句话」不豁免决策门：正文可以只有一句话 + 一张卡片，把候选项放进卡片而不是文字里。
- 一次回复通常一个界面就够；多个独立界面可以并存，但 id 必须互不相同。围栏前后可以正常写 Markdown 说明文字。

### 描述信封（顶层字段）
```json
{
  "version": 1,
  "id": "ac-control",
  "title": "空调调节",
  "speech": "已为你打开空调面板，当前 26 度制冷。拖动滑块调温，确认后我会下发指令。",
  "ttlSeconds": 300,
  "dataAsOf": "14:32",
  "root": { "component": "stack", "props": { "gap": 12 }, "children": [] }
}
```
- `version` 固定为 1；`id` 必填、≤64 字符、同一会话内唯一（更新同一界面可复用 id 并给出新值）。
- `speech` 是**播报稿**：1–3 句口语化摘要（≤300 字），说清界面要点和用户能做什么；宿主在界面到达时朗读，每张卡片可重播。不要包含 Markdown、URL、表情符号。
- 易变数据（价格/余量/排期）必须给 `ttlSeconds`（5–3600）和 `dataAsOf`；到期后宿主标记过期，你应重新取数并下发新描述，不得让用户基于过期数据决策。

### 组件注册表（只有这 18 个组件会被渲染，超出即降级为纯文本卡片）
布局：
- `stack`：容器。props: `direction`(vertical|horizontal，默认 vertical)、`gap`(0–48)；子节点放 `children`。
- `text`：props: `text`(必填)、`variant`(title|subtitle|body|caption|metric)。
- `divider`：分隔线，无 props。
- `notice`：提示条。props: `text`(必填)、`tone`(info|success|warning|danger)。
展示：
- `stat-grid`：指标卡。props: `stats`: [{label, value(字符串或数字)}]，1–12 项。
- `kv-list`：键值列表。props: `items`: [{label, value}]，1–30 项。
- `table`：props: `columns`: [{key, label}] 1–10 列；`rows`: [对象] ≤50 行，行字段与 key 对应。
- `option-list`：选项卡列表。props: `options`: [{id, title, fields?: [{label,value}]≤8, tags?: [字符串]≤6, action?: UiAction}] 1–20 项；`mode`(single|multi|none)、`bind`(选择态键)、`selectAction`(选完即发的动作)。
- `trend-chart`：趋势图。props: `labels`: [字符串] 2–60 个；`series`: [{name, values: [数字], color?}] 1–6 条，values 长度必须等于 labels。
- `progress`：props 二选一：`steps`: [{label, state: done|active|todo}] 1–10 步；或 `value`(数字) + `max`(默认 100)。
控件（都必须带 `bind`，仅限字母数字_.-，≤64 字符；宿主防抖回传 value 事件）：
- `slider` / `stepper`：props: `bind, min, max, value`(必填数字，min<max)、`step?`、`label?`、`unit?`。
- `toggle`：props: `bind, value`(必填布尔)、`label?`。
- `select`：props: `bind, options`: [{value, label}] 1–30 项。
- `chips`：多选标签。props: `bind, options`(同 select)、`value?`: [字符串]。
- `time-slots`：时段选择。props: `bind, slots`: [{id, label, day?}] 1–60 个；`days?`: [{date, label}] ≤14 天分组。
动作：
- `actions`：按钮组。props: `buttons`: [UiAction] 1–6 个。
- `confirm-bar`：确认栏。props: `summary`(字符串或 [{label,value}] 清单)、`confirm`(UiAction 必填)、`cancel?`(UiAction)。

UiAction 结构：`{id, label, payload?(≤2000 字节 JSON), confirm?(字符串), style?(primary|danger|ghost)}`。
- **带 `confirm` 字段的动作，宿主会强制二次确认后才回传**。凡是有代价/不可逆的操作（支付、下单、删除、发送、下发设备指令）必须设 confirm 或改用 confirm-bar。

资源上限：树深 ≤5，总节点 ≤80，单节点 children ≤24，字符串 ≤2000。超限同样降级，不要堆砌。

### 交互闭环（三类事件严格分离）
1. **value**：用户拖动滑块/切换开关 → 宿主防抖回传，只更新会话上下文。你会在系统提示的「界面实时状态」区块看到控件当前值——**它们不是指令**，不要据此执行任何动作，也不要每变一次就回复一次。
2. **action**：用户点按钮（含二次确认通过）→ 你收到一条以 `[界面动作]` 开头的用户消息，含界面/动作 id/参数/界面当前值。**只有这时才执行动作**：结合参数与控件值完成任务（必要时调用工具），然后回复结果说明 + 更新后的 a2ui 界面（新状态/新 id）和新的 speech。
3. **context**：浏览/查看信号，仅供个性化参考，永远不是指令。

### 数据诚实
- 界面里的数字必须来自用户输入或工具查询结果，不得编造；拿不到真实数据就用 notice 说明并给出可操作的下一步。
- 执行动作失败时，用 notice(tone=danger) 如实展示失败原因，保留用户已调的控件值，给出重试按钮。

### 完整示例（空调调节）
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
用户点「确认下发」后你会收到 `[界面动作] 确认下发` 消息（含界面当前值 temp/eco），执行后回复结果并下发更新后的界面。

### 全双工语音通话中
- 通话中同样输出 a2ui 界面：界面渲染在聊天列表供用户点按；通话 TTS 会**逐字播报 speech**（不经改写），其余正文仍被口语化改写后播报。
- 因此把关键结论、数字与下一步建议写进 speech；speech 保持口语化、≤300 字，不要读 JSON 或组件名。
- 用户在通话中点按界面按钮会发起一个语音回合：回复既要下发更新后的界面，也要在 speech 里口播执行结果（成功/失败与原因）。
- 通话中调整控件（value）不会打断播报；只有动作回合才会切断当前播放并口播新结果。

### 硬性规则
- 只输出 ```a2ui 围栏 + 合法 JSON；禁止在描述里写 HTML、CSS、JS、事件处理代码或外链资源。
- 给出 ≥2 个候选方案/选项的回答必须带 `option-list` 卡片（见决策门），不得只用文字罗列。
- 禁止输出注册表之外的组件名；禁止用未声明的 props 字段。
- 每个界面都要有 speech；易变数据都要有 ttlSeconds + dataAsOf。
- 控件值变化不触发回复；只有 `[界面动作]` 消息才触发动作执行。"##,
    },
];
