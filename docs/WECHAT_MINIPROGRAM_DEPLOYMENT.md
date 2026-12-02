# Jcowork 微信小程序上线部署完整方案

**日期**: 2026-12-02
**范围**: 将 `miniprogram/` 原生微信小程序客户端正式发布到微信平台，并完成其依赖的 Jcowork server 生产化部署。涵盖前置条件、服务端部署、微信平台配置、代码上传、审核发布、验收冒烟与运维回滚全流程。

---

## 1. 总体架构

小程序是**纯客户端**，不使用微信云开发/云托管，所有业务都打到自建的 Jcowork server：

```
微信小程序 (miniprogram/)
  │  wx.request  → HTTPS  REST（登录/注册/资料/模型列表）
  │  wx.connectSocket → WSS（/api/ws 流式聊天）
  ▼
公网域名 api.example.com（已 ICP 备案 + 有效 TLS 证书）
  ▼
Nginx :443（TLS 终结、WebSocket Upgrade 转发）
  ▼
jcowork-server 127.0.0.1:3000（axum，单进程）
  ├── users.db / jcowork.db / 每用户 workspace_index.db（SQLite）
  ├── LLM Provider（DeepSeek / Qwen / Moonshot / OpenRouter，HTTPS 出站）
  ├── 邮件通道（SMTP，注册凭据/找回密码）
  └── 短信通道（阿里云 SMS，当前前端已隐藏，可选）
```

要点：
- 小程序只依赖 server 的 `/api/*` HTTP 与 `/api/ws` WebSocket 两类接口；**不依赖** Docling、voice-lite、飞书等边车（那些是 Web 端功能），最小上线只需 server 本体。
- 微信正式环境强制要求：**HTTPS + WSS、域名已 ICP 备案、域名加入小程序合法域名白名单、443 默认端口（不能带自定义端口）、TLS ≥ 1.2**。`http://IP:3000` 只能在开发者工具勾选「不校验合法域名」时用于开发。

---

## 2. 现状盘点（代码事实）

| 项 | 现状 | 位置 |
|----|------|------|
| 客户端形态 | 原生小程序（无 npm 构建步骤，直接导入即用） | `miniprogram/` |
| AppID | `wx0dba27f9a37ea31b`（需确认归属为你方注册的小程序） | `project.config.json` |
| 基础库 | `libVersion 3.5.5`（私有配置 3.17.3） | `project.config.json` / `project.private.config.json` |
| 页面 | login / chat / settings 三页 | `app.json` |
| 默认服务器地址 | `https://api.jcowork.com`（**占位符，上线前必须替换**）；登录页可改地址并持久化到本地存储 | `config.js` |
| 登录方式 | 邮箱密码登录（默认）+ 邮箱注册（图形验证码门槛）+ 找回密码（邮件验证码）+ 管理员密码登录；短信登录前端隐藏（`SMS_LOGIN_VISIBLE = false`，2026-10-11 起），后端接口保留 | `pages/login/login.js`、`utils/api.js` |
| 微信授权 | **未使用** `wx.login` / `wx.getPhoneNumber` / `getUserProfile`，鉴权完全走服务端 JWT | 全代码无调用 |
| 网络 API | 仅 `wx.request` 与 `wx.connectSocket`；**无** `uploadFile` / `downloadFile`（图片消息字段预留但未启用选择图片） | `utils/api.js`、`utils/socket.js` |
| WS 协议 | `wss://host/api/ws?token=<jwt>&conv=<会话ID>`；单连接、指数退避重连、`task_resume` 补发；切后台超 5 秒系统断连，回前台 `ensureConnected()` 恢复 | `utils/socket.js` |
| 管理员门禁 | 初始 admin 账号首次登录强制改密，改密前服务端只放行 `/api/profile*` | `utils/api.js`、server auth |
| 冒烟脚本 | `scripts/smoke_mp_client.js`（协议级）、`scripts/smoke_mp_page.js`（页面级） | scripts/ |

**结论**：需要配置的合法域名只有两类 —— request 合法域名（HTTPS）与 socket 合法域名（WSS），二者可以是同一个域名。无需 uploadFile/downloadFile 域名。

---

## 3. 前置条件清单

### 3.1 微信平台侧

| 项 | 要求 | 说明 |
|----|------|------|
| 小程序账号 | 在 [mp.weixin.qq.com](https://mp.weixin.qq.com) 注册 | **强烈建议企业主体**：个人主体无法开通多数 AI/工具类目，且无法使用微信支付等能力 |
| AppID | 与 `project.config.json` 一致 | 若沿用代码中的 `wx0dba27f9a37ea31b`，确认该 AppID 属于你方账号；否则替换 |
| 服务类目 | 与实际功能匹配 | AI 对话类功能通常需「深度合成」相关类目（如 AI 问答/AI 绘画），微信会要求提供**生成式人工智能服务备案或深度合成算法备案**证明；若仅定位效率工具可尝试「工具 > 效率」，但审核可能按实际功能要求补类目。**这是本项目审核的最大不确定点，建议提前在类目页确认所需资质** |
| 用户隐私保护指引 | 在「设置 → 服务内容声明 → 用户隐私保护指引」中声明 | 收集**邮箱地址**（注册/找回密码）；若恢复短信登录还需声明**手机号**。虽然不调用微信隐私接口，自建表单收集也须声明 |
| 内容安全 | AI 生成内容需符合平台内容规范 | 建议服务端接入微信 `security.msgSecCheck`（文本）对 AI 回复做抽检/全检，或接入其他内容审核服务，降低审核与运营风险 |

### 3.2 基础设施侧

| 项 | 要求 |
|----|------|
| 域名 | 已 ICP 备案（如 `api.example.com`）；备案主体与小程序主体一致或有关联证明更稳妥 |
| TLS 证书 | 有效证书（Let's Encrypt 免费即可），覆盖该域名，TLS ≥ 1.2；证书链完整 |
| 服务器 | 境内云主机（备案要求），2C4G 起步；出站可访问 LLM API 与 SMTP |
| 端口 | 对外仅 80（跳转）/443；3000 只监听 127.0.0.1 |
| 邮件通道 | 生产可用 SMTP（阿里云邮件推送/SendGrid/Gmail 应用密码等）。**不配置则落入 dev 通道：验证码/账号密码只写服务端日志不发信，生产不可用** |
| 短信通道（可选） | 若恢复短信登录：阿里云 SMS 四项凭据 + 签名/模板审核通过 |
| LLM API Key | 至少一个 provider（`DEEPSEEK_API_KEY` / `QWEN_API_KEY` / `MOONSHOT_API_KEY` …），并设置 `JCWORK_DEFAULT_MODEL` |

---

## 4. 服务端生产化部署

### 4.1 构建

```bash
# 构建后端（release）
cargo build --release -p jcowork-server
# 产物：target/release/jcowork-server

# （可选）构建 Web 前端，供同一 server 托管管理后台
cd web && npm ci && npm run build   # 产物 web/dist，server 自动托管
```

> 小程序审核员/管理员可用 Web 端做用户管理、邮件通道配置等，建议一并部署。

### 4.2 环境变量（`.env`）

以 `.env.example` 为模板，生产必改项：

```ini
# 只监听回环，由 Nginx 转发
JCWORK_HOST=127.0.0.1
JCWORK_PORT=3000
JCWORK_DATA_DIR=/var/lib/jcowork/data        # 持久化目录，独立挂载/备份
JCWORK_JWT_SECRET=<openssl rand -hex 32 生成> # 绝不能用默认值

# 邮件通道（注册/找回密码依赖）——显式 smtp，缺凭据直接启动失败，防止静默落入 dev
JCWORK_MAIL_PROVIDER=smtp
JCWORK_SMTP_HOST=smtp.example.com
JCWORK_SMTP_PORT=465
JCWORK_SMTP_USERNAME=...
JCWORK_SMTP_PASSWORD=...
JCWORK_SMTP_FROM=noreply@example.com
JCWORK_MAIL_DAILY_GLOBAL_CAP=500
JCWORK_MAIL_ALLOW_REGISTER=true              # 审核期保持开放注册；上线后可改邀请制

# 短信（当前前端隐藏，可先不配；恢复时再显式 aliyun）
JCWORK_SMS_PROVIDER=auto
JCWORK_SMS_ALLOW_REGISTER=true

# 管理员：首登强制改密；可选绑定手机号
# JCWORK_ADMIN_PHONE=13xxxxxxxxx

# LLM
JCWORK_DEFAULT_MODEL=moonshot:kimi-k2.6
MOONSHOT_API_KEY=sk-...
# 其他 provider 按需

# 小程序用不到，可省略 Docling/语音/飞书配置
```

注意两点（来自 `.env.example` 的既有行为）：
- Web「设置」页保存的邮件/语音配置会**覆盖** `.env` 并在重启后优先生效；排障时先确认数据库里有没有存过配置。
- `provider=auto` 在凭据不全时静默回退 dev 通道（验证码写日志）。生产建议显式 `smtp`/`aliyun`，让缺配置在启动时就报错。

### 4.3 systemd 常驻

`/etc/systemd/system/jcowork.service`：

```ini
[Unit]
Description=Jcowork Server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=jcowork
WorkingDirectory=/opt/jcowork
EnvironmentFile=/opt/jcowork/.env
ExecStart=/opt/jcowork/jcowork-server
Restart=on-failure
RestartSec=3
LimitNOFILE=65536
# 数据目录
StateDirectory=jcowork

[Install]
WantedBy=multi-user.target
```

```bash
sudo useradd -r -s /usr/sbin/nologin jcowork
sudo mkdir -p /opt/jcowork /var/lib/jcowork/data
sudo cp target/release/jcowork-server /opt/jcowork/
sudo cp .env /opt/jcowork/.env && sudo chmod 600 /opt/jcowork/.env
sudo chown -R jcowork:jcowork /opt/jcowork /var/lib/jcowork
sudo systemctl daemon-reload && sudo systemctl enable --now jcowork
curl -s http://127.0.0.1:3000/api/health   # 验证
```

> Docker 亦可（仓库有 `make docker`），但注意 SQLite 数据目录必须挂卷持久化；下文以 systemd 为准。

### 4.4 Nginx（HTTPS + WSS 反向代理）

```nginx
server {
    listen 80;
    server_name api.example.com;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl;
    http2 on;
    server_name api.example.com;

    ssl_certificate     /etc/letsencrypt/live/api.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/api.example.com/privkey.pem;
    ssl_protocols TLSv1.2 TLSv1.3;

    client_max_body_size 50m;          # 上传接口（Web 端用）

    # WebSocket：/api/ws（小程序聊天）及 Web 端其他 ws 路径
    location /api/ {
        proxy_pass http://127.0.0.1:3000;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto https;
        proxy_read_timeout 3600s;      # 长任务流式输出，勿用默认 60s
        proxy_send_timeout 3600s;
        proxy_buffering off;           # 流式事件即时下发
    }

    # Web 前端静态资源（可选，同一 server 托管）
    location / {
        proxy_pass http://127.0.0.1:3000;
        proxy_set_header Host $host;
    }
}
```

关键点：
- `Upgrade/Connection` 头必须转发，否则 `wss://…/api/ws` 握手失败（小程序表现为连接即断）。
- `proxy_read_timeout` 拉长：Agent 长任务可能数分钟持续输出。
- 证书自动续期：`acme.sh` / certbot cron，续期后 `nginx -s reload`。

### 4.5 安全与数据

- 防火墙/安全组：仅放行 80/443（及受限来源的 SSH）；3000 不对外。
- `JCWORK_JWT_SECRET` 泄露 = 任意用户可伪造，务必随机且仅存于 `.env`（600 权限）。
- 备份：每日打包 `{data_dir}`（`users.db`、`jcowork.db`、各用户目录、`providers.json`）；SQLite 建议用 `sqlite3 … ".backup"` 或停写快照，避免热拷贝损坏。
- 短信/邮件全局日限额（`*_DAILY_GLOBAL_CAP`）是防刷的唯一有效闸门，保持启用。

---

## 5. 微信公众平台配置

登录 [mp.weixin.qq.com](https://mp.weixin.qq.com)（小程序账号）：

1. **服务器域名**（开发管理 → 开发设置 → 服务器域名）：
   - request 合法域名：`https://api.example.com`
   - socket 合法域名：`wss://api.example.com`
   - 要求：已备案、HTTPS 证书有效、不能是 IP、不能带端口。域名修改有次数限制（每年有限次），一次配好。
2. **用户隐私保护指引**：声明收集「邮箱地址」（用途：注册、登录、找回密码）；如恢复短信登录再补「手机号」。提交后需平台审核通过。
3. **服务类目**：按 3.1 准备资质；AI 对话功能务必确认深度合成/生成式 AI 备案要求。
4. **内容安全**（建议）：服务端对 AI 回复接入 `msgSecCheck`；保留人工投诉入口（可在 settings 页加反馈邮箱）。

---

## 6. 小程序代码配置与上传

### 6.1 上线前代码修改（仅两处）

1. `miniprogram/config.js`：
   ```js
   const DEFAULT_SERVER_URL = 'https://api.example.com';  // 替换占位符
   ```
2. `miniprogram/project.config.json`：确认 `appid` 为你方小程序 AppID。

可选决策：
- **是否保留登录页「自定义服务器地址」**：该能力方便私有化用户，但审核时可能被质疑「可连接任意第三方服务」。若审核受阻，可临时隐藏地址输入框、硬编码官方域名过审。
- **是否恢复短信登录**：把 `pages/login/login.js` 的 `SMS_LOGIN_VISIBLE` 改回 `true`（需先配好阿里云 SMS 与隐私声明）。默认建议保持邮箱入口。
- `project.config.json` 的 `setting.urlCheck: false` 只影响开发者工具，不影响线上域名校验，可不动。

### 6.2 开发者工具流程

1. 安装[微信开发者工具](https://developers.weixin.qq.com/miniprogram/dev/devtools/download.html)（稳定版）。
2. 「导入项目」→ 目录选 `miniprogram/` → AppID 自动读取。
3. 本地联调：详情 → 本地设置 → 勾选「不校验合法域名…」，服务器地址填 `http://127.0.0.1:3000`（本地 server 用 dev 邮件通道时，注册凭据/验证码在 server 日志里取）。
4. 生产联调：取消勾选校验，登录页地址填 `https://api.example.com`，验证真实域名白名单生效。
5. 「预览」扫码真机调试：重点验证 4G/5G 网络下 WSS 连通、流式输出、切后台再回前台的断线恢复。
6. 「上传」→ 填版本号（如 `1.0.0`）与项目备注 → 代码进入平台「版本管理 → 开发版本」。

### 6.3 体验版

版本管理 → 开发版本 → 「选为体验版」→ 添加体验成员（微信号）→ 扫码体验。审核前让 2–3 名成员完整走一遍注册/登录/聊天流程。

---

## 7. 提交审核与发布

### 7.1 提审材料清单

| 材料 | 说明 |
|------|------|
| 测试账号 | **必须**。审核员无法自助收邮件时最易被拒。提前注册一个专用账号（如 `reviewer@example.com`），在提审备注中写明账号密码；确保该账号可直接登录聊天 |
| 功能说明 | 简述：AI 助手对话、邮箱注册登录、模型切换；说明 AI 内容由大模型生成并附内容安全机制 |
| 类目资质 | 深度合成/生成式 AI 备案号或平台要求的承诺函（按类目页提示） |
| 隐私指引 | 已审核通过（见 5.2） |
| 域名一致性 | 提审版本连接的域名必须已在合法域名白名单中 |

### 7.2 常见驳回原因与对策

| 驳回原因 | 对策 |
|----------|------|
| 类目不符 / 缺 AI 资质 | 补深度合成类目与备案材料；或先以工具类目提审并如实说明功能边界 |
| 无法体验核心功能 | 提供可用测试账号；确保审核期邮件通道正常、注册开放 |
| 内容安全风险 | 接入 msgSecCheck；在对话页展示「内容由 AI 生成」提示 |
| 隐私指引未声明收集信息 | 补邮箱（/手机号）声明 |
| 可连接任意服务器被质疑 | 隐藏自定义地址入口，固定官方域名 |
| 诱导分享/无关营销 | 本项目无此类功能，保持即可 |

### 7.3 发布与回滚

- 审核通过后「版本管理 → 审核版本 → 发布」：可选**全量发布**或**灰度发布**（按比例放量，观察 1–2 天再全量）。
- 回滚：平台支持「版本回退」到上一线上版本（小程序侧）；服务端回滚用 systemd 换回旧二进制 + 数据目录备份恢复。**小程序前端与 server 协议耦合（WS 事件名、REST 字段），回滚任一侧都要确认协议兼容**。
- 每次发版记录：小程序版本号 ↔ server commit ↔ 协议变更点，避免「新前端 + 旧后端」错配。

---

## 8. 验收与冒烟测试

### 8.1 协议级冒烟（复用现有脚本）

```bash
# 1) 生产 server 上取一个真实 token（邮箱登录）
curl -s -X POST https://api.example.com/api/auth/email/login \
  -H 'Content-Type: application/json' \
  -d '{"username":"reviewer","password":"..."}'
# → { token, user_id, ... }

# 2) 跑小程序协议冒烟：地址规范化 / Markdown 解析 / WS 流式 / stop / 断线重连
JCWORK_SMOKE_TOKEN=<token> node scripts/smoke_mp_client.js https://api.example.com
```

### 8.2 真机验收清单

- [ ] 邮箱注册（图形验证码 → 注册即登录 → 收到凭据邮件）
- [ ] 邮箱密码登录 / 退出登录 / 令牌过期自动回登录页
- [ ] 找回密码（邮件验证码 → 新密码可登录）
- [ ] 管理员登录 → 强制改密门禁生效
- [ ] 聊天：流式输出、Markdown 渲染、停止生成、模型切换（settings）
- [ ] 断线恢复：聊天中切后台 >5 秒再回前台，`task_resume` 补发输出
- [ ] 弱网/4G 下 WSS 可连；长任务（>60s）不被 Nginx 掐断
- [ ] 多会话切换（conv 变化重建连接）
- [ ] 开发者工具「不校验域名」关闭后一切正常（证明白名单配置正确）

---

## 9. 运维与监控

| 项 | 做法 |
|----|------|
| 存活监控 | 定时探测 `GET https://api.example.com/api/health`（UptimeRobot/云监控），失败告警 |
| 日志 | `{data_dir}/logs/*.jsonl` 结构化 LLM/工具审计；`journalctl -u jcowork` 看运行日志 |
| 证书 | acme.sh 自动续期 + 续期钩子 reload nginx；监控证书剩余天数 |
| 备份 | 每日 SQLite `.backup` + workspace 打包，异地留存 ≥7 天 |
| 额度 | 关注邮件/短信日限额与 LLM 账单；限额触发时用户侧有明确中文提示（api.js 已本地化） |
| 升级 | server 升级：备份 → 替换二进制 → `systemctl restart jcowork`（SQLite 迁移自动执行）；小程序升级走第 7 节流程 |
| 安全 | 定期轮换 JWT secret（会使全员重新登录，选低峰期）；`.env` 权限 600；依赖 `cargo audit` |

---

## 10. 风险与 FAQ

**Q1：小程序报「域名未加入合法域名」？**
正式环境只认平台白名单。检查：域名已备案、证书有效、白名单里是 `https://` 与 `wss://` 两条、且不带端口。开发阶段可在工具里勾选「不校验合法域名」。

**Q2：WSS 连接立即断开？**
九成是 Nginx 没转发 `Upgrade/Connection` 头，或 `proxy_read_timeout` 太短。用 `wscat -c "wss://api.example.com/api/ws?token=…&conv=test"` 直连验证。

**Q3：切后台聊天断了是 bug 吗？**
不是。微信会在小程序切后台约 5 秒后关闭 socket；本项目已设计为重连 + 服务端 `task_resume` 补发（后台任务在服务端继续执行）。回前台自动恢复。

**Q4：审核员收不到注册邮件？**
确认 `JCWORK_MAIL_PROVIDER=smtp` 且凭据完整（auto 缺配会静默落入 dev 通道只写日志）；确认 Web 设置页没有存过覆盖配置；直接给审核员预置测试账号最稳。

**Q5：个人主体能上线吗？**
能注册小程序，但 AI 对话相关类目基本对企业主体开放，且备案/资质要求更高。建议企业主体。

**Q6：需要把 Docling / voice-lite 也部署到生产吗？**
小程序核心链路不需要。它们服务 Web 端文档索引与语音通话；若 Web 管理后台也要完整功能，再按 `make setup-docling` / `make setup-voice-lite` 另行部署（仅监听 127.0.0.1，不暴露公网）。

**Q7：`https://api.jcowork.com` 是什么？**
代码里的占位默认地址，不是真实服务。上线前必须替换（6.1），否则用户首次打开会连到一个不存在的服务器。

---

## 11. 上线时间线（建议）

| 阶段 | 内容 | 预估 |
|------|------|------|
| D1–D5 | 域名备案（若未备案，这是最长路径，通常 1–3 周）、小程序账号注册/认证、类目资质确认 | 并行启动 |
| D1–D2 | 服务器就位：构建、`.env`、systemd、Nginx + 证书、邮件通道、LLM key | 1–2 天 |
| D2 | 平台配置：合法域名、隐私指引、类目；代码改 `DEFAULT_SERVER_URL`/AppID | 0.5 天 |
| D3 | 开发者工具联调 + 真机预览 + 协议冒烟 + 体验版 | 1 天 |
| D4 | 准备测试账号与资质材料，提交审核 | 0.5 天 |
| D4–D11 | 微信审核（通常 1–7 天，AI 类目可能更久/多次往返） | 等待 |
| 过审后 | 灰度发布 → 观察 → 全量；进入第 9 节运维常态 | 1–2 天 |

**关键路径**：ICP 备案与 AI 类目资质是最不可控的两项，务必第一天启动；纯技术部署（server + 域名配置 + 上传提审）2–3 天即可完成。