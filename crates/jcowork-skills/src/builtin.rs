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
- **Diagrams & charts**: when the 流程图画板 (flow_canvas) skill is enabled, render every architecture/flow/trend chart as its canvas JSON block (`data-flow-canvas`) plus the single inline canvas script, following that skill's deck rules; never hand-roll static SVG chart scripts and never hide the canvas toolbar via CSS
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
        name: "流程图画板",
        description: "HTML 文档中的架构图/流程图/趋势图默认用画板绘制：只读展示，悬停图右上角点「编辑」后可拖拽修改并保存回 HTML 文件。",
        hidden: false,
        content: concat!(r##"## Skill: 流程图画板 — Editable Flowchart & Trend Canvas

启用本技能后，你生成的 HTML 文档中**所有图——架构图、流程图、框图、步骤图、趋势图（折线/面积图）等——默认都用下方的「画板」绘制**，**禁止**手写静态 div/SVG 图。画板**默认只读展示**（不显示工具栏和提示条）；鼠标悬停到图上时右上角出现「编辑」按钮，点击后才显示编辑选项、才能修改；点「完成」回到只读。

### 工作流程
1. 先判断图的类型：结构/流程类（架构、流程、框图）建模为 nodes+edges；趋势/对比类（随时间变化、多系列对比）建模为 kind=chart 的 labels+series。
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
- `shape`：`rounded`(过程，默认) / `rect`(矩形模块) / `diamond`(判断分支) / `ellipse`(开始/结束) / `para`(输入/输出)。可选 `fill`/`stroke`/`text` 覆盖配色。
- `edges` 可选 `label`（分支条件如"是/否"）和 `dashed: true`（虚线）。
- 坐标：x/y 是节点左上角，单位 px。布局建议：纵向流程上下间距 100–130，横向分支左右间距 220–260；判断节点用 diamond 且分支边必须带 label；节点文字逐字保留用户内容，可用 \n 换行。
- 初始坐标认真排布，保证打开即美观；`data-height` 按图高度设置（默认 520）。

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
- 交付时告知用户：图默认只读；鼠标悬停图右上角点「编辑」进入编辑（拖节点/双击改文字/拖数据点改值），点「完成」回只读；修改自动暂存，点「保存」持久化。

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
];
