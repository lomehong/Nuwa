# 09 · Web 控制台设计（v3）

状态：已定稿（2026-10-17）。替代 v2（2026-10-16）。M0–M6 的 axe、5k 基准、E2E 与回滚演练是 2026-10-18 历史快照。2026-10-27 main 基线 v0.17.0：Batch1/2 已完成，Batch3/4 已本地实现，Batch5 observations/schema v13 已本地实现并完成聚焦验证（ADR-027 / DES-027），Batch6 reservations/schema v14 已本地实现、最终检查待完成（ADR-028 / DES-028）；验证时点见 docs/07 §D，不代表完整 workspace/平台/GitHub/systemd 验证；未升版/发版、执行生产迁移或部署。

当前批次顺序：Batch1/schema v10、Batch2/schema v11 已完成 → **Batch3 配置/schema v12 已本地实现** → **Batch4 可信验证/路径护栏已本地实现、最终检查待完成（该批不增 schema）** → **Batch5 observations（信号观察）/schema v13 已本地实现并完成聚焦验证** → **Batch6 reservations（预留）/schema v14 已本地实现、最终检查待完成**。既有验证门或池/镜像不等于后续批次验收已完成。

决策摘要：

- **形态**：`nuwa serve` 内托管 React 19 + TypeScript + Vite 单页应用；JSON API `/api/v1`；前端产物 `rust-embed` 编进单二进制。
- **鉴权**：登录页 + HMAC 签名 HttpOnly 会话 Cookie + CSRF 双提交；不再是 Basic Auth。
- **可观测**：一仓一进程不变，新增 runner 身份、后台心跳、run 生命周期、按日信号聚合；支持卡单识别与人工重排。
- **交付**：M0 线上 P0 热修独立发布；M1–M6 完成后一次性替换旧控制台，随 v0.2.0 发布。
- **配置边界**：`nuwa.env` 是保存输入源，不是活进程权威；生效按各实例不可变启动证据确认（ADR-025），重启由 systemd 编排（v2 D3）；UI 令牌与上报令牌分离（v2 D2）。
- **替代**：v2 D1「挂 serve 进程内服务端渲染、零 JS 框架」。

## 0 · 版本演进

| 版本 | 日期 | 形态 | 结论 |
|---|---|---|---|
| v1 | 2026-10-16 | `serve` 内嵌单页 SSR | 打通"问题单可见" |
| v2 | 2026-10-16 | 三页 SSR（总览/详情/设置）+ G1–G5 + D2 独立 UI 令牌 | 上线 v0.1.5；实测暴露 P0 缺陷与运维盲区 |
| v3 | 2026-10-17 | SPA + JSON API + 会话鉴权 + runner 遥测 | 本文档 |

v2 的 D2（令牌分离）与 D3 的 env 保存输入/受控重启边界继续有效；Batch3 明确文件不是活进程权威，生效须逐实例启动证明（ADR-025）。D1（SSR 零 JS）被本版替代。

## 1 · 定位

控制台是自愈系统的**地面站**，只服务所有者一人。它必须让无人值守可信（可见）、在系统承认需要人时接手（处置）、把边界配置集中（治理）、让每次修复可回溯（审计）。

控制台不是通用监控，也不是 GitHub 的替代品：

- PR 审查、合并、CI 重跑仍在 GitHub；控制台只展示结论并深链。
- 不做指标采集与告警路由；只消费山海经中的问题单、运行与事件。
- 不做多用户、RBAC、第三方 SaaS。

**信息主轴是"项目"**：一个仓库 = 一个 runner + 一个队列 + 一份配额 + 一条修复历史，控制台按项目组织（见 §21）。

## 2 · 用户与四个打开时刻

| 时刻 | 问题 | 入口 |
|---|---|---|
| 例行巡视 | 系统还健康吗？机器在干什么？ | 总览 |
| 事件响应 | 什么需要我？下一步做什么？ | 总览"需要你处理" → 详情 |
| 审计回溯 | 这次修复做了什么、证据在哪？ | 详情 → 证据/会话 |
| 边界治理 | 配置对不对？改动何时生效？ | 设置/运行器/活动 |

## 3 · 目标与非目标

### 3.1 目标

1. **运维可见性**：每个仓库的 runner 活着、在修哪条单、卡在哪个阶段、今日配额用了多少，一屏可答。
2. **卡单处置**：`triggered` / `fixing` 卡死可识别、可一键重排；`escalated` / `rejected` 可复核后重开。
3. **配置与安全**：修复 env 键错误、反射型 XSS、CSRF；配置有校验、连接测试、生效差异、重启保护与审计。
4. **易用与视觉**：信息架构、响应式、搜索/排序/分页、证据链、会话转录、双主题与无障碍。
5. **多仓库与趋势**：按仓库聚合 runner/配额/问题单，展示上报、PR、合并、拒绝、token 的趋势。

### 3.2 非目标

- 多仓库并发池（docs/07 A-3 后半）、runner 镜像矩阵。
- GitHub OAuth、PR 内联审查/合并、CI 重跑。
- 多用户/RBAC、对外 SaaS。
- 指标采集、告警路由、Prometheus 端点。
- 仓库在线注册与在线编辑 `nuwa.repo.json`。
- SSE/WebSocket、CSV 导出、批量操作、移动原生 App。

## 4 · 现状诊断（v3 的直接动因）

以下缺陷均在 v0.1.5 实现与本机实测中确认：

| 级别 | 问题 | 位置/证据 |
|---|---|---|
| P0 | 设置页读写小写 `nuwa_*` 键，进程只读大写 `NUWA_*`。已有配置显示为空，保存后对 runner 无效 | `settings.rs` `ENV_KEYS` vs `main.rs` `env_d("NUWA_…")`；本地 POST 后 env 文件出现小写键 |
| P0 | 总览筛选说明直接把 query 参数拼进 HTML，反射型 XSS | `ui.rs` `state_note` 构造与插入；`?state=<img onerror=…>` 原样回显 |
| P0 | 所有写操作无 CSRF 防护；Basic 凭证会被浏览器自动携带 | `/ui/reopen`、`/ui/sync`、`/settings/save`、`/settings/restart` |
| P1 | rejected 问题单展示 reopen 按钮，但 POST 只允许 escalated，点击返回 409 | `ui.rs` `reopen` 状态检查 |
| P1 | 配额耗尽在写心跳之前提前返回，"主动待命"被误判为"机器已死" | `work_once` 配额闸与 `store.heartbeat` 的顺序 |
| P1 | 心跳是全局单行，多仓库互相覆盖；修复进行中不续跳，长修复看起来像死了 | `shanhaijing` heartbeat 表；`work_once` 只在领单前写 |
| P1 | `triggered`/`fixing` 无人工恢复路径，进程被杀后永远卡住 | 状态机无 `triggered/fixing → new` |
| P1 | 重启按钮可在修复中杀掉 work，无确认、无活动 run 检查 | `settings.rs` `restart_services` |
| P2 | 漏斗窄屏换行散架、箭头几乎不可见；标题列被挤成一词一行 | 本地 600px 实测 |
| P2 | 活动流被同指纹 `reported dedup` 刷屏 | 每次上报写一条 event |
| P2 | 详情页缺验证证据、diff、CI 结论、token/耗时、会话 | 只有时间线 + 堆栈 + PR 链接 |
| P2 | 无搜索/排序/分页；三页 HTML/CSS 各自内联重复 | `ui.rs` / `settings.rs` |

结论：问题不是"换皮"，而是信息模型不足以支撑运维，且存在必须修的安全与状态缺陷。

## 5 · 架构

### 5.1 运行形态

```mermaid
flowchart LR
    B["浏览器 SPA<br/>React 19 + Vite"] -->|"/api/v1/* JSON"| S["nuwa serve<br/>axum 单进程"]
    B -->|"/ 静态资源"| S
    C["青鸟采集器"] -->|"POST /ingest"| S
    S --> DB[("SQLite<br/>山山海经")]
    W["nuwa work × N<br/>一仓一进程"] --> DB
    S -->|"systemd 查询/重启"| SD["systemd units"]
```

- 单二进制、单端口、无外部服务；TLS 仍由前置代理按需终止。
- `nuwa serve` 同时提供：SPA 静态资源、JSON API、ingest、health。
- `nuwa work` 一仓一进程不变；新增 runner 遥测写入。
- 生产/开发都不要求 Node 常驻；Node 只在构建期使用。

### 5.2 后端模块

```
crates/nuwa/src/
  serve.rs          # 路由、AppState、中间件（替换 main.rs 的 run_serve）
  session.rs        # 会话签名/校验、CSRF、登录限速
  api/
    mod.rs          # 路由聚合、统一错误、请求日志
    auth.rs         # login/logout/me
    overview.rs     # 漏斗、需处理、活动 run、队列、健康摘要
    issues.rs       # 列表、详情、时间线、reopen/requeue、转录
    runners.rs      # 列表、重启
    events.rs       # 事件分页/过滤/聚合
    settings.rs     # schema、读写、测试、重启
    system.rs       # 版本、DB、uptime、systemd
    trends.rs       # 趋势桶
  web.rs            # rust-embed、SPA fallback、静态缓存
  settings.rs       # env schema、大小写迁移、原子写入（保留文件名）
  main.rs           # CLI + work 遥测接线
crates/shanhaijing/src/
  lib.rs            # 既有 Store 扩展
  migration.rs      # PRAGMA user_version 有序迁移
web/
  package.json / package-lock.json / vite.config.ts / tsconfig.json
  index.html
  src/
    app/            # 路由、AppShell、Providers
    components/     # 设计系统原语
    features/       # overview/issues/issue-detail/runners/events/settings
    lib/            # api client、query keys、format、auth
    styles/tokens.css
```

约束：

- SQL 只在 `shanhaijing` crate；API handler 不写裸 SQL。
- 既有 `repair.rs` / `deliver.rs` / `guard.rs` 的修复与护栏行为不变；只增加遥测返回值与进度回调。
- vendored `crates/rpi-*` 零改动。
- 新依赖必须兼容 workspace MSRV（当前 1.79）；若某个前端/服务端依赖要求更高，先评估并同步提升 `rust-version`（CI 使用 stable），在本设计实施记录中注明。

### 5.3 前端

- React 19 + TypeScript + Vite；React Router（路由）；TanStack Query（服务端状态与轮询）；Zod（表单校验）；Tailwind CSS v4 + 设计令牌；lucide-react 图标；clsx。
- **不引入组件库**（避免模板化外观与体积）；在 `components/` 内自建 Button/Badge/Card/Table/Dialog/Toast/Field 等原语。
- 图表自绘 SVG，不引图表库。
- 无 Redux；服务端状态归 Query，UI 状态本地化。
- 所有文本中文优先；时间用 `Intl.DateTimeFormat` 本地化，数据存储与 API 用 UTC epoch ms。

### 5.4 构建与嵌入

- `web/` 独立 npm 工程，提交 `package-lock.json`；`web/node_modules`、`web/dist/*` 不提交，但提交 `web/dist/.gitkeep` 以保证 fresh clone 的 `cargo build` 能编译。
- release：Node 24 → `npm ci` → `npm run build` → `cargo build --release`；`rust-embed` 在 release 编入 `web/dist`。
- debug：`rust-embed` 从磁盘读取 `web/dist`；本地开发用 `npm run dev`（Vite 5173，代理 `/api` 与 `/ingest` 到 7321）。未构建前端时返回一段"请先构建前端"的提示文本，不返回 500。
- SPA fallback：仅对非 `/api`、非 `/ingest`、非 `/health`、且不带文件扩展名/非 `assets/` 前缀的 GET 返回 `index.html`；其余未命中返回 404。
- 缓存：`assets/*`（带 hash）一年 immutable；`index.html` no-cache；API no-store。
- 依赖：`axum-extra`（cookie）、`hmac` + `subtle`（会话）、`rust-embed` + `mime_guess`（资源）、`tower-http`（压缩/安全头/请求日志）。

### 5.5 兼容与回滚

- 旧 `/ui`、`/issue/:fp`、`/settings` 已在 v0.2.0 移除：`/ui*` 308 到 `/`，`/issue/{fp}` 308 到 `/issues/{fp}`，`/settings` 直接由 SPA 提供。
- 旧 `heartbeat` 表保留；`work` 在 v0.2.x 内继续 best-effort 写全局心跳，便于回滚到旧二进制。v0.3 删除双写与旧表。
- 数据库迁移只增列/增表，不删不改语义；回滚到旧二进制时旧代码仍可读写核心表。
- 部署前保留 `nuwa.prev` 与停服 DB 备份。

## 6 · 鉴权与安全

### 6.1 登录态

- `POST /api/v1/auth/login { "token": "…" }`：只与 `NUWA_UI_TOKEN` 比较，绝不回退到部署在各采集服务上的 `NUWA_INGEST_TOKEN`。
- 成功返回 `204` 并设置：
  - `nuwa_session`：`HttpOnly; SameSite=Strict; Path=/; Max-Age=<NUWA_SESSION_TTL_SECS>`（默认 86400）；`NUWA_COOKIE_SECURE=always`，或 `auto` 且请求带可信 `X-Forwarded-Proto: https` 时加 `Secure`。直接 HTTP 部署使用 `auto` 不会加 Secure；生产建议 TLS 代理 + `always`。
  - `nuwa_csrf`：非 HttpOnly，供双提交读取；`SameSite=Strict; Path=/; Max-Age=<NUWA_SESSION_TTL_SECS>`。
- 会话值：`v1.<exp_ms>.<nonce>.<hmac_sha256(key, "v1.<exp_ms>.<nonce>")>`，base64url。`key = SHA256(startup_generation || ui_token)`；每次 serve 启动生成随机代际，重启或改 UI 令牌都会使旧会话失效，避免内存撤销表清空后已登出的 Cookie 恢复有效（ADR-019）。
- `GET /api/v1/auth/me`：返回 `{ authenticated, local_mode, expires_at_ms }`；若 CSRF Cookie 缺失则补发。
- `POST /api/v1/auth/logout`：清除两个 Cookie，并在当前 serve 代际内撤销该会话。

### 6.2 本地模式

- 仅 `NUWA_UI_TOKEN` 为空时进入本地模式：API 视为已认证（`local_mode=true`），不显示登录页，但**仍下发 CSRF Cookie 并要求写操作携带令牌**，防止本机浏览器被跨站写。是否配置 `NUWA_INGEST_TOKEN` 不影响控制台本地模式；非回环监听且无 UI 令牌时 serve 拒绝启动。
- 生产必须设置 UI 令牌；`/api/v1/system` 在本地模式下给出醒目警告。

### 6.3 CSRF 与同源

- 除 `/auth/login`（登录引导，尚无会话）外，所有 `POST/PUT/PATCH/DELETE` 要求：
  - `nuwa_csrf` Cookie 存在；
  - `X-NUWA-CSRF` 头与 Cookie 常量时间相等；
  - 若带 `Origin`，其 host 必须与请求 `Host` 一致（前置代理需保留 Host）。
- 失败返回 `403 forbidden`，不泄露细节。
- 不使用 `Authorization: Basic`；不提供 CORS。

### 6.4 登录限速

- 每 IP 5 次失败 / 10 分钟；成功清零。超限返回 `429 rate_limited` 与 `Retry-After`。
- 进程内 `Mutex<HashMap<IpAddr, LoginBucket>>`，定期清理过期项；单进程部署足够。
- 令牌比较使用常量时间实现（`subtle`）。

### 6.5 安全响应头与 CSP

```
Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self';
  img-src 'self' data:; font-src 'self'; connect-src 'self';
  frame-ancestors 'none'; base-uri 'none'; form-action 'self'
X-Content-Type-Options: nosniff
Referrer-Policy: no-referrer
X-Frame-Options: DENY
Permissions-Policy: camera=(), microphone=(), geolocation=()
```

- 前端不使用内联 `<script>` / `style`；动态颜色通过类名或数据属性，不用 `style=`。
- 主题初始化用独立的 `theme-init.js`（`public/`，由 Rust 以静态资源提供）。
- 开发模式（Vite 5173）不施加生产 CSP；生产由 `serve.rs::security_headers` 统一施加。

### 6.6 密钥处理

- API 只返回 `{ set, last4, updated_at_ms }`；永不返回完整密钥。
- 事件、日志、审计只记录 key 名，不记录值。
- 设置写回保留注释与未知键；Unix 下 `chmod 600`；临时文件 + rename 原子替换。
- 请求日志不记录 body、Cookie、Authorization。

## 7 · 数据模型

### 7.1 迁移

- `PRAGMA user_version` 从 0 开始；`migration.rs` 定义有序迁移，事务内执行，幂等。
- 打开连接即设置：`journal_mode=WAL`、`busy_timeout=5000`、`synchronous=NORMAL`、`foreign_keys=ON`。
- v0 → v1：
  1. `issues` 增 `state_changed_at INTEGER NOT NULL DEFAULT 0`、`owner_runner_id TEXT`。
  2. `events` 增 `repo TEXT`、`actor TEXT`。
  3. 新建 `runners`、`runs`、`signal_daily`。
  4. 建索引。
  5. 回填：`state_changed_at = COALESCE(最近 state_changed 事件 ts, last_seen)`；`events.repo` 从 issues 回填。
  6. `PRAGMA user_version = 1`。
- 不建议删除旧列/旧表；旧 `heartbeat` 表保留到 v0.3。

### 7.2 `issues` 增列

| 列 | 类型 | 含义 |
|---|---|---|
| `state_changed_at` | INTEGER | 最近一次状态迁移时间（ms），用于卡单判定 |
| `owner_runner_id` | TEXT | 当前或最近一次领取该单的 runner；重排时清空 |

所有 `set_state` 同时写 `state_changed_at`；回归重开、reopen、requeue 都清空 owner 与冷却。

### 7.3 `runners`

```sql
CREATE TABLE IF NOT EXISTS runners (
    id                  TEXT PRIMARY KEY,
    repo                TEXT NOT NULL,
    host                TEXT NOT NULL,
    pid                 INTEGER,
    started_at          INTEGER NOT NULL,
    heartbeat_at        INTEGER NOT NULL,
    status              TEXT NOT NULL,          -- starting|idle|working|standing_down|error
    current_fingerprint TEXT,
    phase               TEXT,                   -- claim|repair|verify|deliver|ci
    provider            TEXT,
    model               TEXT,
    daily_pr_limit      INTEGER,
    repo_path           TEXT,
    service_unit        TEXT,
    config_json         TEXT NOT NULL DEFAULT '{}',
    last_error          TEXT
);
```

- `config_json` 存放 runner 实际生效的非敏感配置（`interval_secs`、`ci_timeout_secs`、`max_turns`、`max_tokens`、`failing_check`、`forbidden_paths_count` 等），供设置页做「文件值 vs 运行值」对比；**不得写入任何密钥**。
- `offline` 不落库：`now - heartbeat_at > max(3 × 心跳间隔, 90s)`，心跳间隔 = `max(5s, min(15s, interval))`；由 API 计算。
- `status=standing_down` 表示配额耗尽主动待命；`error` 表示最近一次环境/预检错误，进程可能已被 systemd 重启。

### 7.4 `runs`

```sql
CREATE TABLE IF NOT EXISTS runs (
    id                TEXT PRIMARY KEY,         -- Nuwa 生成的 attempt id
    harness_run_id    TEXT,
    fingerprint       TEXT NOT NULL,
    runner_id         TEXT NOT NULL,
    repo              TEXT NOT NULL,
    started_at        INTEGER NOT NULL,
    finished_at       INTEGER,
    phase             TEXT NOT NULL,            -- claim|repair|verify|deliver|ci|done
    outcome           TEXT,                     -- success|repair_failed|budget_exceeded|
                                                -- delivery_failed|ci_red|interrupted|aborted
    ci_verdict        TEXT,                     -- success|failure|timeout|unavailable
    turns             INTEGER DEFAULT 0,
    tokens_uncached   INTEGER DEFAULT 0,
    tokens_cached     INTEGER DEFAULT 0,
    provider          TEXT,
    model             TEXT,
    root_cause        TEXT,
    change_stat       TEXT,
    branch            TEXT,
    commit_sha        TEXT,
    pr_url            TEXT,
    pr_opened_at      INTEGER,
    verification_ok   INTEGER,
    verification_detail TEXT,
    session_dir       TEXT,
    error             TEXT
);
```

- 领单即插入 `runs` 行；进程被杀会留下 `finished_at IS NULL`。work 启动时把本 runner 名下未完成的 run 标记 `outcome=interrupted`、`finished_at=now`。
- `verification_detail` 与 `change_stat` 截断存储（建议 16KB / 4KB），完整证据仍在 `sessions/<short_fp>/verification.txt`。
- 失败路径同样落库：`repair_failed` / `budget_exceeded` / `delivery_failed` 把错误链截断（建议 16KB）写入 `error`；验证门失败时错误文本包含检查输出摘要。
- `session_dir` 由服务端生成，API 从不接受客户端路径。

### 7.5 `signal_daily`

```sql
CREATE TABLE IF NOT EXISTS signal_daily (
    fingerprint TEXT NOT NULL,
    repo        TEXT NOT NULL,
    day         TEXT NOT NULL,                  -- YYYY-MM-DD (UTC)
    count       INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (fingerprint, repo, day)
);
```

- 每次上报 upsert `count + 1`；替代"每次 dedup 写一条 event"。
- 趋势页与"今日上报"统计直接读此表。
- 首次上报、回归、状态迁移仍写 `events`。

### 7.6 `events` 增列

| 列 | 类型 | 含义 |
|---|---|---|
| `repo` | TEXT | 事件所属仓库；配置/系统事件为空 |
| `actor` | TEXT | `owner` / `runner` / `system`；历史事件为 NULL |

新增事件 kind：`requeued`、`config_migrated`、`restart_requested`、`runner_started`、`runner_stopped`、`runner_error`、`decision`、`memory_updated`、`memory_deleted`、`ci_watch`。保留既有：`reported`、`state_changed`、`pr_opened`、`ci_green`、`ci_red`、`ci_timeout`、`merged`、`config_changed`。Batch2 的 `ci_watch` 状态迁移与 CI 观察审计由 Store 和其他本地后果同事务提交。
`decision` 是结构化决策 trace（ADR-015）：detail 为 `{stage, decision, reason, details}` JSON；活动页与问题时间线渲染为「stage · decision — reason」一行，原始 JSON 保留在 title 中。

系统事件的合成指纹：配置变更/迁移用 `__config__`，重启请求用 `__system__`，runner 生命周期用 `__runner__:<runner_id>`。控制台遇到这些前缀时显示"系统"标签，不当作问题单链接。

`record_event` 签名扩展为 `(fingerprint, repo, actor, kind, detail)`；既有调用点补齐 repo/actor。历史行 `repo`/`actor` 为 NULL，读取时按空处理。

### 7.7 索引与保留

```sql
CREATE INDEX idx_issues_state_last ON issues(state, last_seen DESC);
CREATE INDEX idx_issues_repo_last  ON issues(repo, last_seen DESC);
CREATE INDEX idx_events_ts         ON events(ts DESC);
CREATE INDEX idx_events_kind       ON events(kind, ts DESC);
CREATE INDEX idx_runs_fp           ON runs(fingerprint, started_at DESC);
CREATE INDEX idx_runs_started      ON runs(started_at DESC);
CREATE INDEX idx_signal_day        ON signal_daily(day, repo);
```

- 每日清理：`events` 超过 `NUWA_EVENT_RETENTION_DAYS`（默认 90）、`runs` 超过 365 天；审计事件（`config_changed`/`config_migrated`/`restart_requested`）保留 `max(NUWA_EVENT_RETENTION_DAYS, 365)` 天，不低于一年。
- `runners` 中离线超过 30 天的行清理；在线/最近活跃的保留。
- 清理失败不影响主流程；记录一次 `runner_error`/标准错误输出即可（不写事件，避免自激）。

### 7.8 Store 方法（新增/调整）

- 迁移：`migrate()`。
- runner：`upsert_runner`、`heartbeat_runner`、`set_runner_status`、`list_runners`。
- run：`start_run`、`update_run_phase`、`update_run_progress`、`finish_run`、`mark_interrupted`、`latest_run`、`runs_for`。
- 查询：`counts`、`list_issues(filter)`、`attention`、`similar_issues`、`trends(range)`。
- 动作：`reopen(fingerprint, actor)`、`requeue_stuck(fingerprint, force, actor)`。
- 信号：`report_signal` 内改为 `signal_daily` upsert；首次/回归事件照旧。
- 保留既有 `claim_ready_issue`、`set_state`、`set_pr` 等；`prs_opened_since` 改为按 PR URL 去重统计（`runs` 为主，迁移前 `issues.pr_opened_at` 回退）。

### 7.9 Batch2 · CI 所有权与记忆证据（schema v11，已实现）

- `ci_watches` 唯一绑定 `(slug, pr_number, head_sha)`，关联 repo/fingerprint/run/PR URL 不可挪用，重复登记不复活终态；新增 `claim_token`、`claim_generation`、`claim_until`，所有权与 `next_check_at` 排程分离。claim TTL 120s、每 10s 续租，后台每轮最多 20 条且逐条领取；前台 `wait_for_delivery` 和 serve 共用 claim/计划/处理器，不绕过活跃持有者或未来检查，前台超时/取消保留持久 watch。
- `claim_ci_watch_owned` / `claim_due_ci_watches_owned`、续租、错误写回和 `finish_ci_watch_owned` 均检查 token/代际/有效期及精确关联。最终事务原子提交 watch、精确 run 的 CI 结论、适用时的 issue 失败收敛、记忆及审计；失败回滚，旧观察不得拒绝新一轮交付。watch 的 green/red 与 run/API 的 success/failure 分开。
- PR 快照严格解析 state/merged/head；不可读/畸形、CI 未完成与超时不作红灯。head 改变为终态 `head_changed`、不跟随替换 head；green+open 继续观察，green+merged 可发布记忆，closed 即使绿也不发布。红灯关闭前核验 open/同 SHA 与当前交付归属，关闭后再确认 closed/同 SHA 才允许计数重试；外部关闭/合并不自动重开/回滚。
- `repair_memory_evidence` 独立保存每个来源的内容、有效性与撤销时间/原因，唯一键 `(repo, fingerprint, source_kind, source_id, commit_sha)`，额外校验 PR URL。来源：`ci_green`（source id 为 watch id）、`local_verification`（run id）、`legacy_unknown`（迁移旧记忆，只可见不可注入）。`repair_memory.disabled` 仍只代表人工偏好，不代表证据有效性。
- red/closed/head_changed 为精确 watch/SHA/PR 的 CI 来源撤销并保留 tombstone（撤销记录，即使未曾绿），不抹除其他提交/独立来源；迟到 green 不得恢复该来源或刷新其摘要。直接红灯不创建/淘汰摘要；每仓普通裁剪只约束最近 50 条未停用摘要、保留停用摘要和证据/tombstone。显式 DELETE 是另一个动作，会同事务移除该记忆摘要和证据。
- v10 → v11 迁移保留旧摘要内容与 disabled，来源标为 `legacy_unknown`；当前支持版本为 v13（§7.11）。升级必须停全部旧写者及自动重启入口、一致备份 DB/WAL 与 env，不支持混跑；源库版本、隔离副本验证和恢复对应旧二进制/备份见 docs/08，**生产迁移尚未执行**。
- **不可消除的 GitHub close TOCTOU 限制**：远端没有原子 expected-head close，关前/关后快照和本地租约无法消除已发出的 close 与 push/merge 的竞态；除非不执行自动 close，否则残余风险始终存在。本批没有新增禁用自动 close 的配置开关，不宣称绝不误关或外部 exactly-once。

### 7.10 Batch3 · 保存元数据与不可变启动快照（schema v12，已本地实现）

- 新增 `config_saved(env_id TEXT PRIMARY KEY, revision TEXT NOT NULL, saved_at_ms INTEGER NOT NULL)`，只存版本元数据；`runners.startup_config_json TEXT` 可空，保存脱敏非密钥启动证据。迁移不编造旧文件 revision 或旧 runner 证明，旧实例缺快照保持 unknown；不触及更高 schema。
- `env_id` 是解析符号链接/最近存在祖先后的绝对文件身份（Windows 小写），revision 是随机 UUID，不是秘密、内容 hash 或密钥 hash。`Store::with_config_save` 的 `BEGIN IMMEDIATE` 串行化同 DB 协作写者的读/校验/备份/替换/版本/键名审计；GET 的文件值与 saved revision 来自同次事务读快照。文件与 DB commit 仍不原子，替换后失败为 `config_save_indeterminate`，不一致显示 unknown。
- `StartupConfig` 格式版本 1：`process_instance_id/role/runner_id/runner_instance_id/env_id/started_at_ms/loaded_revision/revision_reason/values`。values 只含角色适用非密钥实际值、source、reason；URL 去 userinfo/query/fragment，疑似敏感值省略并给出原因。原始密钥只在内存比较，不进入 snapshot、DB、审计或日志。
- 真实接线是 `serve::startup_state`、`run_work_with_environment` → `run_runner`：实际解析后的值/来源写入快照。每个 OS 进程一个 UUID，pool 在派生/等租约前取一次输入，各 worker 共享进程身份但 runner 实例不同。`set_runner_startup_config` 核验有效 lease instance、仅首次设置（完全相同重试可接受）；接管清空，心跳/仓库配置刷新不能覆写，旧代际不能补写后继实例。
- `loaded_revision` 要求启动环境 `NUWA_CONFIG_REVISION` = 文件 marker = DB revision，且该角色全部适用可写 schema 输入与文件精确相等（包括密钥与缺失/存在，在内存中）。缺环境 marker、外部 fallback、歧义语法等保持 unknown；相同明文值/文件 marker/最新 runner 不替代证明。显式 CLI 覆盖可保留 managed input revision 证明，最终值另标 `cli`；active 不表示 CLI 值与文件相等，来源不明/无法解释的覆盖使证明失效。
- 持久化 saved/unversioned/unknown、生效 active/stale/unknown、在线 online/offline/unreported 独立；离线可保留历史 active，但不代表运行，配置 unit 未上报/无快照不能猜测。`restart_pending/effective_diff` additive 保留为弃用兼容字段，UI 不再使用其作为激活权威。所有者来源/手工编辑约定见 §13.2，升级停写与一致备份见 docs/08；**生产迁移未执行**。

### 7.11 Batch5 · 可审计观察与调用方权威（schema v13，已本地实现并完成聚焦验证）

- `Signal` 的 `observed_at`（epoch 毫秒）、`environment`、`release_sha`、`source_event_id` 均为默认缺省的可选字段；指纹算法不变，旧 payload 继续原回归行为。新增 `signal_observations`，存 id/fingerprint、独立 `received_at_ms`/`observed_at_ms`、环境/版本/来源事件、调用方 `trusted_source`、`time_status`、`disposition`、`duplicate_of`；不是 issue 状态时间线的替代品。
- 每问题单按 `received_at_ms DESC, id DESC` 保留最近 100 条，另外按**接收时间**清理超过 30 天的回执；不按 observed_at 淘汰。旧问题单不从 first_seen/last_seen 或事件回填观察，空数组不证明从未上报。v12 → v13 增量建表/索引及版本更新同事务，失败保留 v12；所有者授权、停写/备份/副本验证规程见 docs/08，**无生产操作**；当前 schema v14 见 §7.12。
- 字符串限制为 environment/release/trusted source 各 128 UTF-8 字节、source event 256 字节；空白/控制字符/超限拒绝，不截断身份。时间状态为 `missing/invalid/future/untrusted/trusted`：非正整数或晚于接收时间仍保留，但不能授权；合法时间也必须有调用方授信才可信。来源已授信与时间可信是两件事，页面分别显示。
- 权威仅由 `report_signal_with_source` 调用方传入。CLI 显式 `nuwa ingest --trust-observations <source-id>` 是 **OWNER ATTESTATION**：所有者核验导入时钟、来源事件 ID、环境与精确 release 关系；不是密码学证明。HTTP bearer/token 鉴权永不授信，payload 不能自授信；UI 不提供把自报字段升级为权威的操作。
- merged/rejected 只有可信有效采集时间**严格早于**已知正值 `state_changed_at` 才标 `delayed`、不重开；相等、终态时间未知、缺失/无效/未来/未授信时间沿用原回归。去重仅在保留的同 fingerprint、可信 source/event 身份内比对采集时间/环境/release 的精确元数据，冲突拒绝，匹配记 `duplicate`；每条接收仍计 occurrences 和接收日 daily，不承诺全局 exactly-once。
- 适用的可信有效回归观察有明确 environment、完整 40/64 位十六进制 release（统一小写），且采集时间严格晚于 `evidence.recorded_at` 时，撤销匹配 repo/fingerprint/SHA 的证据；delayed/duplicate/muted 不作新撤销依据。**即使记忆手动 disabled 也撤销证据**，不清除开关、不影响独立提交，启用不复活证据；环境/版本关系仍是所有者确认，不是部署集成。
- 单回执的聚合/状态/观察/适用撤销同事务；HTTP 元数据错误为有界通用 400、不回显 payload。JSONL 逐回执事务，预校验不是批原子，运行期失败可能部分接收并保留之前提交，响应说明数量。
- **无部署/健康集成**：API/UI 的 `deployment_status` 与 `recovery_status` 均为 `unknown`；merged、CI green 与上报版本不证明已部署/恢复。手动 disabled 撤销修正后的本地聚焦验证已完成；后端/迁移、严格 clippy、架构与追溯证据见 docs/07 §D / ADR-027，UI 结果见 §10.5。本次仅文档、未运行测试/构建，不覆盖 Batch4 失败记录；完整 workspace/web 套件留给最终验证任务。

### 7.12 Batch6 · 持久准入与最终用量闸（ADR-028 / DES-028，schema v14）

- `pr_slots` 记录 repo、准入时间/UTC 日、state、PR URL、可选 API `created_at_ms` 与本地 `confirmed_at_ms`；`pr_slot_deliveries` 关联精确交付。`BEGIN IMMEDIATE` 内核验 delivery token/generation/expiry 并计数预留；reserved/requested/ambiguous/consumed 占额，released 不占。
- claim TTL/释放、重启与 prune 不退款；跨午夜/接管复用同槽位及原准入日。请求前安全 supersede 原子转移 reserved；请求后不得挪用。确认同 repo + PR URL 归并槽位，消费与适用 issue/run/watch 同事务。GitHub 创建证据缺失/无效则 unknown，不把本地确认时间当作创建时间。
- v13 → v14 的表/索引/历史归并/版本同事务、失败保留 v13；历史 runs/issues/已完成 deliveries 按 repo + PR URL 去重，无 URL 保留独立证据，旧 GitHub 创建时间 unknown；未确认 requested/ambiguous 保守占位。停全部旧写者/自动重启、WAL 一致备份、隔离副本及 pending 复核见 docs/08；禁止混跑、直接降级与 TTL/猜测退款。
- work/pool/独立 fix 的创建在 push 尝试前预留，请求前最终幂等检查并写 requested；branch-only 不占。预 push PR 拒绝释放问题单、不计 attempt；postpush 门禁拒绝保留分支、intent/run/槽位恢复证据，只有确认无 PR 才允许终结释放/条件清理，响应丢失/未知不退款。恢复采用精确 head/base，不保证 GitHub 外部 exactly-once。
- token 模型前仓库已知用量 `>=` 限额拒绝，最终个体/仓库为 `>`；cached/uncached 各取当前 run 持久值与报告最大值、避免重复计数，含跨窗口当前修复，失败 work/独立 fix 也单调记账。按 run started_at 聚合，monthly 为滚动 30 天非自然月。运行中/并发/provider 部分或未知 usage 可超支，无 token 预留或费用硬 cap，不能撤回花费。
- API/UI 准入槽位与历史 PR 观察分离，限额为进程上报观测而非中心统一策略，见 §8.6。当前仅 Store 186（timestamp/CLI refinements 前）、quota 3（refinements 前）通过；delivery 42 项及全部最终 gates 待确认，不预记 UI/TS/构建通过，证据见 docs/07 §D。

## 8 · 运行器遥测与卡单处置

### 8.1 身份

- `nuwa work` 新增：
  - `--runner-id` / `NUWA_RUNNER_ID`，默认 `"{hostname}:{repo}"`，只允许 `[A-Za-z0-9._:-]`。
  - `--service-unit` / `NUWA_SERVICE_UNIT`，默认 `nuwa-work`，用于控制台重启。
- 启动即 `upsert_runner`；同一 id 多进程属于配置错误，文档明确唯一性要求。
- 若多个 runner 共用同一 systemd unit，控制台重启该 unit 会影响全部；部署建议一 runner 一 unit（或 systemd 模板），页面在重启确认中显示影响范围。

### 8.2 心跳

- 后台任务每 `max(5s, min(15s, interval))` 更新：
  - `heartbeat_at`、`status`、`current_fingerprint`、`phase`；
  - `turns`/`tokens`（修复中由进度回调提供）；
  - `provider`/`model`/`daily_pr_limit`/`repo_path`/`service_unit`，以及 `config_json` 中的非敏感有效配置（interval/ci_timeout/max_turns/max_tokens/check/禁改路径数量）。
- 主循环的每个阶段也立即更新一次，不等定时器。
- 配额耗尽：`status=standing_down` 且继续心跳；不得在心跳前提前 return。
- 预检失败：写 `status=error` + `last_error` + 心跳后退出；systemd 重启后再次注册。

### 8.3 run 生命周期与进度

1. 领单成功：`start_run(id=uuid, fingerprint, runner_id, repo, started_at, phase=claim)`，设置 issues `owner_runner_id`。
2. 开始修复：`phase=repair`；`RepairJob` 增加 `progress: Option<Arc<dyn Fn(RepairProgress) + Send + Sync>>`，事件汇在每次 `TurnEnd` 回调 `{turns, uncached_tokens, cached_tokens}`；心跳任务每 5s 落库。`RepairReport` 增加 `session_dir` 与 `context`（模型窗口/自动压缩次数/最终消息数）；`DeliverReport` 增加 `verification_detail` 与 `change_stat`。
3. 修复完成：写入 `harness_run_id`、`turns/tokens/compactions/context_window/messages`、`root_cause`、`session_dir`、`phase=verify`。
4. 验证/交付：写入 `verification_ok/detail`、`change_stat`、`branch/commit/pr_url/pr_opened_at`、`phase=ci`。
5. CI：写 `ci_verdict`；成功 `outcome=success`；红 `outcome=ci_red`；超时/不可读 `outcome=success` + `ci_verdict=timeout|unavailable`，问题单保持 `pr_open` 等人工处理。
6. 完成：`phase=done`、`finished_at`。

升级 detail 前缀统一：`repair_failed:`、`delivery_failed:`、`budget_exceeded:`、`ci_red:`，供 attention 的 `reason_code` 稳定映射。

遥测写入全部 **best-effort**：失败只写 stderr，不阻断修复/交付。

### 8.4 卡单判定

```
healthy_owner = owner 存在
                AND owner.status = 'working'
                AND owner.current_fingerprint = fp
                AND now - owner.heartbeat_at <= stuck_after

stuck = state ∈ {triggered, fixing}
        AND NOT healthy_owner
        AND now - max(state_changed_at, owner.heartbeat_at or 0) > stuck_after

stuck_after = min(max(3 × interval, floor), 72h)
floor = NUWA_STUCK_AFTER_SECS（默认 300s，范围 60–86400）
```

- `interval` 取 owner runner 的 `config_json.interval_secs`（缺失/非法回落 30s）。`NUWA_STUCK_AFTER_SECS` 只是窗口**下限覆盖**（默认 300s）：短轮询 runner 也至少等 floor，慢轮询 runner 仍按 `3 × interval` 抬高；取大后再封顶 72h。
- owner 不存在（NULL 或 runner 已删除）时只用 `state_changed_at`。
- owner 心跳新鲜、状态 working、`current_fingerprint` 匹配 → 不判卡单（长修复正常）。
- owner 已 idle/standing_down/error 或已转向别的单，且超过阈值 → 判卡单。
- 总览"需要你处理"新增 `stuck` 项；问题单列表可筛 `stuck=1`。
- **只识别、不自动重排**。原因：无法证明另一个 runner 一定不在工作；自动重排可能双开分支/PR。

### 8.5 动作语义

| 动作 | 允许的起始状态 | 结果 | 附加 |
|---|---|---|---|
| `reopen` | `escalated`、`rejected`、`ignored` | → `new` | 清冷却、清 owner、重置 attempts；`reason` 写入 owner 审计并进入下一轮 OWNER NOTE |
| `requeue` | `triggered`、`fixing` | → `new` | 仅当 `stuck`；body 的 `force` 为 JSON 布尔（`true` 才生效，`"1"` 字符串不是合法布尔）可跳过卡单检查；清冷却/owner；事件 `requeued` detail=`stuck requeued by owner` |
| 非法状态 | 其他 | `409 invalid_state` | 不改变数据 |

- 两个动作都走 Store 内的显式方法，不把 `triggered/fixing → new` 加进通用 `can_transition`，避免 runner 误用。
- 动作后由 runner 下一轮正常 `claim_ready_issue` 领取。

### 8.6 配额与待命

- `NUWA_DAILY_PR_LIMIT` 是创建进程解析的每仓 UTC 日准入预算；同 DB 按 repo 共享持久槽位，不是按 runner 分配。`pr_slots_today` 包含当日 reserved/requested/ambiguous/consumed，released 不计；原准入日不随重试/确认改变。
- projects/runners additive `pr_slots_today` 用于准入进度；`prs_today` 保留按 PR URL 去重的创建/历史本地观察统计（runs/issues 的 `pr_opened_at`），不能代替槽位计数，也不能把旧观察升级为 GitHub 创建证据。
- runner 卡展示「UTC 准入槽位 / 本进程上报值」与独立「UTC 今日确认 PR（创建 / 本地观测记录）」；项目工位/台账展示槽位，项目分母 `pr_limit` 是 runner 上报值的**观测最大值**，runner `daily_pr_limit` 是该进程上报值。二者都不是中心统一硬上限，各进程配置不同会影响准入策略。
- 满额时 `standing_down` 不作故障，心跳仍写；UTC 新日可重新准入，但旧 pending 不因此释放或重记今日。UI 不提供 TTL/手工退款按钮，不承诺午夜会解决全部待命原因（token 闸、provider 等亦可待命）。

### 8.7 多仓库展示

- 2026-10-18 起后端引入 `repos` 注册表（schema v2；仅展示身份：repo/name/url/description），通过 `/api/v1/repos` 增删改查；仓库内容（`failing_check`/`forbidden_paths`/`notes`）仍来自目标仓 `nuwa.repo.json` 与 runner 心跳，只读。前端在项目台账合并展示注册表与心跳：已登记但未上报的仓库列在台账底部「已登记 · 等待首个心跳」，已上报项目在工位编辑/取消登记（不停止 runner、不改目标仓）；仅有心跳的仓库标记「未登记」并可从身份预填登记。
- 每仓库展示：runner 在线状态、当前单、配额、最近错误、checkout 路径、`failing_check`（由 runner 心跳写入 `config_json` 上报）。
- 同一仓库多 runner 的情况允许显示，但本期部署约定一仓一进程；UI 不假设唯一。
- 总览、问题单、趋势均支持 repo 过滤。

## 9 · API 契约（v1）

### 9.1 约定

- 前缀 `/api/v1`；除 `auth/login` 外均需会话（本地模式除外）。
- JSON；请求/响应 UTF-8；时间 epoch ms（UTC）。
- 列表分页：`page`（1 起）、`page_size`（默认 50，最大 200）；响应 `meta.total`。
- 排序：`sort=last_seen|first_seen|occurrences|severity|state`，`order=asc|desc`；severity 按 critical>high>medium>low 权重，state 按生命周期顺序。
- 错误：

```json
{ "error": { "code": "invalid_state", "message": "state is pr_open, not escalated/rejected", "fields": {} } }
```

| code | HTTP | 场景 |
|---|---|---|
| `unauthorized` | 401 | 未登录/会话过期 |
| `forbidden` | 403 | CSRF/同源校验失败 |
| `not_found` | 404 | 指纹/runner 不存在 |
| `invalid_state` | 409 | 动作与当前状态不符 |
| `conflict` | 409 | 并发 sync/重复动作 |
| `validation_failed` | 422 | 字段校验失败（`fields` 给出字段错误） |
| `rate_limited` | 429 | 登录限速 |
| `upstream_error` | 502 | GitHub/LLM 调用失败 |
| `not_supported` | 501 | 非 systemd 环境要求重启 |
| `internal` | 500 | 其他；不回显内部细节 |

### 9.2 端点

#### 认证

| 方法 | 路径 | 说明 |
|---|---|---|
| POST | `/auth/login` | body `{token}`；成功 204 + Cookie；失败 401/429 |
| POST | `/auth/logout` | 清 Cookie；需 CSRF |
| GET | `/auth/me` | 会话状态；补发 CSRF Cookie |

#### 总览

`GET /overview?repo=`

```json
{
  "counts": { "new": 2, "triggered": 0, "fixing": 1, "pr_open": 7, "merged": 1, "rejected": 0, "escalated": 0 },
  "attention": [
    { "fingerprint": "…", "title": "…", "state": "escalated", "severity": "high",
      "repo": "…", "last_seen_ms": 0, "stuck": false,
      "reason_code": "repair_failed", "reason_text": "修复 runner 失败，需要复核",
      "pr_url": null }
  ],
  "active_runs": [
    { "id": "…", "fingerprint": "…", "title": "…", "repo": "…", "runner_id": "…",
      "phase": "repair", "started_at_ms": 0, "turns": 6, "tokens": 17500 }
  ],
  "queue": { "ready_count": 3, "next": [{ "fingerprint": "…", "title": "…", "severity": "high", "occurrences": 17 }] },
  "health": { "runners_total": 2, "runners_online": 2, "working": 1, "idle": 1,
              "standing_down": 0, "error": 0, "reports_today": 12, "prs_today": 2 },
  "ci_24h": { "green": 12, "red": 1, "timeout": 0, "pending": 1 }
}
```

`ci_24h.pending` = 当前处于 `ci` 阶段的活跃 run 数；其余三项为过去 24h 的 `ci_green/ci_red/ci_timeout` 事件计数。

attention 排序：escalated > stuck > rejected > pr_open 且最近 24h 有 `ci_timeout`；同级按 `last_seen_ms` 升序（越久越靠前）。

`reason_code` 映射：

| reason_code | 来源 | 文案 |
|---|---|---|
| `repair_failed` | escalated detail 前缀 | 修复 runner 失败，需要复核 |
| `delivery_failed` | escalated detail 前缀 | 验证/交付失败，需要复核 |
| `budget_exceeded` | escalated detail 前缀 | token 预算超限，需要复核 |
| `ci_red` | escalated/rejected detail 前缀 | CI 红灯，PR 已关闭 |
| `pr_closed` | sync 写入的 rejected | PR 未合并被关闭 |
| `stuck` | 卡单判定 | 疑似卡单，runner 心跳已过期 |
| `ci_timeout` | 最近 24h 的 `ci_timeout` 事件 | CI 超时，需要人工查看 |

#### 问题单

`GET /issues?state=new,fixing&severity=high&repo=&language=&q=&stuck=1&attention=1&sort=last_seen&order=desc&page=1&page_size=50`

```json
{
  "data": [{
    "fingerprint": "…", "title": "…", "repo": "…", "language": "go",
    "severity": "high", "state": "fixing", "occurrences": 17,
    "first_seen_ms": 0, "last_seen_ms": 0, "state_changed_at_ms": 0,
    "pr_url": null, "ci_verdict": null, "owner_runner_id": "…", "stuck": false
  }],
  "meta": { "page": 1, "page_size": 50, "total": 12 }
}
```

- `ci_verdict` 取该问题单最近一次 run 的结论；无 run 时为 null。
- `attention=1` = `escalated` 或 `rejected` 或 `stuck` 或（`pr_open` 且 24h 内有 `ci_timeout`），与总览"需要你处理"同一集合。
- `q` 对 title 与 fingerprint 做 `LIKE`（转义 `%`/`_`），长度上限 128。
- `state` 逗号分隔；未知值返回 422。

`GET /issues/{fp}`

Batch5 additive 响应（§7.11）：`observations` 最多 100 条，按接收时间/id 倒序；每条含 `id/fingerprint/received_at_ms/observed_at_ms/environment/release_sha/source_event_id/trusted_source/time_status/disposition/duplicate_of`，可选元数据为 null。`deployment_status`、`recovery_status` 固定 `unknown`；下方仅保留原响应主体示例，当前完整响应还须包含上述新增字段。

```json
{
  "issue": { "...": "同上" },
  "stack_sample": "…",
  "timeline": [{ "kind": "state_changed", "detail": "claimed by runner", "ts_ms": 0, "actor": "runner", "repo": "…" }],
  "runs": [{ "id": "…", "started_at_ms": 0, "finished_at_ms": 0, "phase": "done",
             "outcome": "success", "ci_verdict": "success", "turns": 6,
             "tokens_uncached": 17000, "tokens_cached": 500, "provider": "zai",
             "model": "glm-5.3-flash", "root_cause": "…", "change_stat": "…",
             "branch": "agent/fix/…", "commit_sha": "…", "pr_url": "…",
             "pr_opened_at_ms": 0, "verification_ok": true,
             "verification_detail": "…", "error": null }],
  "similar": { "count": 4, "items": [{ "fingerprint": "…", "state": "merged", "last_seen_ms": 0 }] }
}
```

- `runs` 返回最近 10 次，按 `started_at` 降序；`session_dir` 仅服务端使用，不在此响应中返回。
- `timeline` 默认最近 200 条；当前返回原始事件（服务端不做聚合），历史上报的按小时聚合只在 `/events?aggregate=1` 提供；详情时间线是否复用该聚合留待 M3 决策。
- `similar` 用完全相同 title，排除自身；`count` 为同名问题单总数，`items` 最多 5 条。
- 当前响应另有只读 `ci_watch`（无 watch 时 null）：`state`、`last_verdict`、`last_checked_at_ms`、`next_check_at_ms`、`check_attempts`、`last_error`。state 包括 `pending/green/red/merged/closed/expired/head_changed`；`head_changed` 是停止观察替换 head 的终态，不是新 head 的失败。watch 结论 green/red 与 `runs[].ci_verdict` 的 success/failure 不混用；租约凭据不暴露给页面。
- 问题详情「信号回执」展示接收/采集时间、环境、发布 SHA、来源事件 ID、授信来源、时间状态、处置与重复关联；以普通文本渲染元数据，不截断为另一身份。处置为 `new/deduped/cooldown/muted/regression/delayed/duplicate`，与状态迁移事件分开。旧问题单/超保留期可为空，缺元数据显示未提供，不推断为已授信。
- 回执区域分别显示来源授信与时间状态，部署/恢复均显示未知，并明确「PR 已合并不等于已部署，也不等于运行时已恢复」；未知或缺失字段不渲染为成功，不因收到 release 声明改变状态。回执数量不等于 occurrences，迟到/重复也计数，去重只限保留历史。

`GET /issues/{fp}/transcript?run_id=&page=1&page_size=20`

```json
{
  "data": [{
    "seq": 21, "role": "assistant", "ts_ms": 0,
    "blocks": [
      { "type": "thinking", "text": "…" },
      { "type": "text", "text": "…" },
      { "type": "tool_call", "name": "read", "arguments": { "path": "calc.go" } },
      { "type": "tool_result", "name": "read", "text": "…", "is_error": false }
    ]
  }],
  "meta": { "page": 1, "page_size": 20, "total": 30, "truncated": false, "empty": false }
}
```

- `run_id` 省略时取该指纹最近一次有 `session_dir` 的 run；指定时必须属于该指纹，否则 404。
- 只解析 `kind=entry, type=message`；映射 user / assistant（thinking、text、toolCall）/ tool_result。
- 单个块按 UTF-8 字节上限 16KB 截断（text / thinking / tool_result 与序列化后的 tool_call 参数），命中时该块带 `truncated: true`；超限的 tool_call 参数替换为 `<truncated: N bytes>` 短预览，避免单个调用占满页面。
- 总读取上限 2MB（超出取末尾并标记 `truncated=true`）；按消息分页，`page_size` 默认 20、最大 100，非法值 422。
- 无 run/无会话返回 `{ "data": [], "meta": { "empty": true } }`。

#### 动作

| 方法 | 路径 | body | 成功 | 失败 |
|---|---|---|---|---|
| POST | `/issues/{fp}/reopen` | `{reason?}` | 204 | 404/409 |
| POST | `/issues/{fp}/requeue` | `{force?: bool, reason?}` | 204 | 404/409/422 |
| POST | `/sync` | — | 200 汇总 | 409（并发）/500（本地存储）/502（缺 token 或 30s 超时；单个 PR 的上游失败是 200 + `errors[]`） |
| POST | `/runners/{id}/restart` | — | 202 | 404/409（已有重启在编排）/422（unit 缺失或非法）/501 |

`/sync` 响应：

```json
{ "checked": 7, "merged": 1, "rejected": 0, "still_open": 5,
  "errors": [{ "fingerprint": "…", "message": "pulls/12 502: Bad Gateway" }] }
```

- 30s 超时；进程内互斥，已有 sync 时返回 409。
- 只更新已存储的 PR 状态；不创建/合并 PR。
- **单条 PR 查询失败不终止对账**：该问题单的结果行是 `error : <fp> — <message>`，进入 200 响应的 `errors[]`；`still_open` 只统计真实 open 的 PR，`skip` 仍表示 PR URL 无法解析。前端必须展示 `errors[]`。
- `reconcile_all` 返回 `Err` 只代表本地存储/序列化失败 → 500 `internal`；缺 token 与 30s 超时仍为 502 `upstream_error`。

#### 运行器

`GET /runners`

Batch6 additive 响应：每项 `pr_slots_today` 为仓库级 UTC 准入槽位，`prs_today` 为独立历史观察；`daily_pr_limit` 是本进程上报值。下方保留其余响应示例，完整语义见 §8.6。

Batch3 additive 字段：下述每个 runner 还包含 `configuration: ProcessConfigDto`（§7.10），仅代表该 runner 租约实例；旧 `effective/config_json` 保留用于仓库遥测，不作为配置激活权威。

```json
{ "data": [{
  "id": "host:spike-target", "repo": "example.com/spike-target", "host": "host",
  "pid": 123, "started_at_ms": 0, "heartbeat_at_ms": 0,
  "status": "working", "offline": false,
  "current_fingerprint": "…", "phase": "repair",
  "provider": "zai", "model": "glm-5.3-flash",
  "daily_pr_limit": 5, "prs_today": 2, "pr_slots_today": 3,
  "repo_path": "/opt/nuwa/repo/spike-target",
  "service_unit": "nuwa-work", "last_error": null,
  "effective": { "interval_secs": 30, "ci_timeout_secs": 600, "max_turns": 30, "max_tokens": 1500000,
                 "failing_check": "go test ./...", "forbidden_paths_count": 5 }
}]}
```

#### 事件

`GET /events?kind=state_changed,ci_red&repo=&fingerprint=&from_ms=&to_ms=&aggregate=1&page=1&page_size=50`

```json
{
  "data": [{ "fingerprint": "…", "kind": "state_changed", "detail": "…", "ts_ms": 0,
             "repo": "…", "actor": "runner", "count": 1, "first_ts_ms": 0, "last_ts_ms": 0 }],
  "meta": { "page": 1, "page_size": 50, "total": 100 }
}
```

- `aggregate=1`：仅对 `kind=reported` 记录按 fingerprint + UTC 小时分组合并（同一 fingerprint 落在同一 UTC 小时的记录即归入同组，不要求记录在时间线上严格连续），返回 `count/first_ts_ms/last_ts_ms`；其他 kind 不参与分组、原样返回。
- v0.2 起不再为 dedup 写 `reported`，所以聚合主要服务历史数据。
- 过滤后最多扫描最近 5000 条事件（聚合与分页都基于该上限）；更早的数据不返回，M3 如需完整历史再引入游标/归档。

#### 趋势

`GET /metrics/trends?range=7d|14d|30d|90d&repo=`

```json
{
  "range": "14d",
  "buckets": [{
    "day": "2026-10-17",
    "reports": 12,
    "new_issues": 2,
    "prs_opened": 1,
    "merged": 1,
    "rejected": 0,
    "tokens": 17500,
    "ci_green": 3,
    "ci_red": 0
  }],
  "totals": { "reports": 120, "new_issues": 18, "prs_opened": 9, "merged": 6,
              "rejected": 1, "tokens": 180000, "median_time_to_pr_secs": 95 }
}
```

- 日桶 UTC；缺失日补 0。
- `median_time_to_pr_secs` 用 `runs.started_at → runs.pr_opened_at`（为空则忽略）。
- 迁移前的历史 PR 从 `issues.pr_opened_at` 回退计入 `prs_opened`，避免部署当月趋势断崖。

#### 设置

`GET /settings`

响应节选（schema/文件元信息/审计等字段仍保留）：

<augment_code_snippet mode="EXCERPT">
````json
{
  "values": { "NUWA_PROVIDER": { "value": "zai", "source": "env" } },
  "saved": { "env_id": "/opt/nuwa/nuwa.env", "revision": null, "state": "unversioned", "reason": "not_saved" },
  "processes": [{ "role": "work", "runner_id": null, "snapshot": null, "activation": "unknown", "freshness": "unreported", "last_seen_at_ms": null, "reason": "startup_snapshot_unavailable" }]
}
````
</augment_code_snippet>

- 非密钥返回明文 `value`；密钥只返回 `set/last4/updated_at_ms`。
- `values.source`: `env`（文件值，路径项例外为当前路径）或 `default`，不是活进程来源。values 与 saved revision 来自同次保存事务读快照；全部 schema 项 `requires_restart=true`。
- `saved{env_id,revision,state,reason}` 与 `processes[]` 为 additive 字段，完整快照结构与三轴含义见 §7.10。process 含 role、runner_id、snapshot、activation、freshness、last_seen_at_ms、reason；snapshot.values 显式标记 `file/environment/default/cli/derived/runtime/override/unknown`，不能选最新 runner 代替全局生效状态。
- `restart_pending/effective_diff` 保留但弃用：前者是旧审计时间比较，后者是合并的旧心跳遥测差异（仅非密钥），**均不是逐进程激活证据、不驱动 UI**。
- `unknown_keys` 只返回键名，不返回值。
- env 文件不存在时返回 `env_exists=false`，`values` 使用默认值，页面允许保存以创建文件（不再 500）。
- `env_permissions` 在非 Unix 返回 `n/a`。

`PUT /settings`

```json
{ "values": { "NUWA_INTERVAL": "60", "NUWA_GITHUB_TOKEN": "" } }
```

- 空密钥 = 保持不变；非空则替换。
- 未知 key 返回 422（防止拼写错误静默丢失）；`NUWA_ENV_FILE` 等高级只读键不可写。
- 校验失败 422，`fields` 给出 `{ "NUWA_INTERVAL": "必须是 1–86400 的整数" }`。
- 成功返回 `{ "changed": ["NUWA_INTERVAL"], "restart_required": true }`。
- 每个变更 key 写 `config_changed` 事件（actor=owner，detail=key）。
- 历史小写已知键随保存规范化，变更/迁移键以键名 `config_changed` 审计；不记录值。
- 非空 PUT 为 unversioned/不一致文件建立新随机 UUID revision，即使 `changed=[]`；一致且无变更/迁移的 no-op 保留 revision、`restart_required=false`，空 PUT 不建立版本。保存不改启动 env_store、Secrets 或 live auth，`restart_required` 不是激活完成证明。
- 同 DB 保存串行，文件及 `.bak` 受保护同目录 tempfile + sync + persist 原子替换（Windows 同样适用；Unix 写入前 0600、Windows ACL 所有者负责）。文件与 DB **不原子**：替换后失败/任务结果不明为 500 `config_save_indeterminate`，重新读取再复核，不盲目回滚；file/DB 不一致是 unknown。

`POST /settings/test`

<augment_code_snippet mode="EXCERPT">
````json
{ "target": "github", "candidate": "saved" }
````
</augment_code_snippet>

- 显式 `candidate=saved` 取文件+默认，不允许 draft values；`draft` 取同一次文件读取+草稿 values（旧请求默认 draft）。**不回退 live env/key**，测试不保存、不证明激活；未知键/非标量 422，已知值只接受字符串/数字/布尔，对象/数组/null 422。
- github：`GET https://api.github.com/rate_limit`（只验证令牌有效与可达，不耗配额）。显式空 token 直接 422，不回落环境变量。
- llm：调用 provider 的轻量端点；若需真实生成，body 明确 `max_tokens=1`，UI 二次确认并提示可能产生极小费用。
  - 空 `NUWA_MODEL` / `NUWA_BASE_URL` / `NUWA_PROVIDER` 表示未设置，使用 provider 默认（provider 默认 `anthropic`），不回退运行中环境。
  - zai：默认 base `https://open.bigmodel.cn/api/coding/paas/v4`、默认模型 `glm-5.3-flash`；`ZAI_API_KEY` 显式空值 422。改变 base URL 必须显式提供草稿 key，不把保存/活进程 key 带到另一 host。
  - anthropic：探测 base 固定 `https://api.anthropic.com`，catalog 未知或缺失回退首项；`ANTHROPIC_API_KEY` 显式空值 422。**探测的未知模型回退不代表实际 runner 行为**：实际 resolver 对显式未知模型报错，启动证据保留请求且不虚构已解析 model/base；缺省才选 catalog 首项。
  - faux：完全离线，无需 key 与网络。
- 探测总超时 10s；返回 `{ ok, detail }`；网络失败/非 2xx/超时 502 `upstream_error`，不回显 provider 响应体（可能引用请求）。

`POST /settings/restart`

```json
{ "force": false }
```

- 进程内重启互斥（与 `POST /runners/{id}/restart` 共用）：已有重启在编排 → 409 `conflict`，不写审计也不起子进程。
- 有活动 run（`runs.finished_at IS NULL`）且 `force=false` → 409 `conflict`，body 含 `active_runs`。
- 成功返回 `202`（已编排，尚未重启完成）。
- 通过 `systemd-run --on-active=2 systemctl restart <units>` 编排；units = `NUWA_SERVE_UNIT`（默认 `nuwa-serve`）+ `NUWA_RUNNER_UNITS`（默认 `nuwa-work`，逗号分隔）。
- unit 名先做白名单校验（`[A-Za-z0-9@._:-]`，且不得以 `-` 开头，否则 `systemctl` 会当作选项），用参数数组执行，绝不拼 shell；非法值 422。
- 未配置任何 unit → 501 `not_supported`（不写审计、不起子进程）；非 systemd 环境或 helper 3 秒内未返回（超时即 kill）→ 501，但先写 `restart_requested` 审计（尝试发生过）。

#### 系统

`GET /system`

Batch3 additive `configuration: ProcessConfigDto`（§7.10）只报告**此 serve 进程**的启动证据，不替所有 work 作结论；设置 `processes[]` 汇总实例与配置但未上报的 unit，runner 页面逐行显示各自证据。

```json
{
  "version": "0.2.0",
  "build_commit": "…",
  "started_at_ms": 0,
  "uptime_secs": 3600,
  "db_path": "/opt/nuwa/shanhaijing.db",
  "db_size_bytes": 45056,
  "local_mode": false,
  "services": [{ "unit": "nuwa-serve", "active": "active" }, { "unit": "nuwa-work", "active": "active" }]
}
```

- systemd 不可用时 `active="n/a"`，不视为错误。
- 不做远程 shell；只读状态与受控 restart。

## 10 · 信息架构与页面

> 2026-10-20 起本节按 **§21 项目维度重构** 演进：项目成为主导航（铭牌栏 + 台账 + 工位），状态条取代健康胶囊条，总览以"项目分诊"开篇。下文描述的是 v3 原始形态，差异以 §21 为准。

### 10.1 全局外壳

- 左侧 232px 导航：女娲标志 + 版本；总览、问题单、运行器、活动、基准、设置、服务、架构图；设置展开连接/执行/治理/环境四个视图；本地模式下底部显示"本地模式 · API 无鉴权"。
- 顶栏：页面标题/面包屑、⌘K 全局搜索、主题切换、会话菜单。
- 健康条：serve、runner 在线/总数、队列待领、运行中、今日 PR 配额；「需处理 N」（attention 计数）置首、danger 色、链接 `?attention=1`，计数增长时向屏幕阅读器礼貌播报。异常项可点击跳转。
- <1024px：导航收为抽屉 + 底部四项主导航；健康条横向滚动。
- 全局状态：离线横幅（API 不可达）、401 自动跳登录、错误边界、toast、骨架屏。
- 路由：`/` 即 SPA 控制台；旧书签 `/ui*` 308 到 `/`、`/issue/{fp}` 308 到 `/issues/{fp}`；`/settings` 重定向到 `/settings/connection`（连接/执行/治理/环境四区，各自一个视图）；`/system` 为服务页；`/architecture` 为架构图页（内嵌 `/architecture.html`，见 §10.10）。

### 10.2 登录页

- 居中卡片：标志、标题"女娲 · 补天"、密码输入（UI 令牌）、进入按钮。
- 错误文案：令牌错误、限速、网络不可达；不区分"令牌不存在"与"令牌错误"。
- 本地模式跳过登录，直接进入并在系统页与各设置视图显示"本地模式，无鉴权"警告。

### 10.3 总览

优先级从高到低：

1. **需要你处理**：escalated / stuck / rejected / CI 超时。每卡包含原因、仓库、时间、主行动（复核重排 / reopen / 查看详情）。空态："暂无需要你处理的事项"。
2. **正在发生**：活动 run 卡片，阶段条（领取 → 修复 → 验证 → 交付 → CI）、用时、turns、tokens、runner、仓库；点击进详情。无活动 run 时显示队首 3 条与待领数量。
3. **系统健康**：runner 磁贴（状态、心跳、当前单、配额条）+ CI 24h 绿/红/超时/待定 + 今日上报/PR。
4. **趋势**：7/14/30/90 天切换，上报、新单、PR、合并、拒绝、tokens 的紧凑柱线图；hover/键盘显示数值；日桶按 UTC 标注。
5. **状态漏斗**：7 态计数与箭头；点击进入带筛选的问题单页；窄屏横向滚动。
6. **最近活动**：生命周期事件；历史上报可聚合；点击进入事件页。

### 10.4 问题单列表

- 筛选栏：搜索、状态多选、严重度、仓库、语言、仅需处理、排序、清除。
- 表格列：严重度石 + 标题（副行短指纹）、状态、仓库、次数、最近出现、PR/CI、归属 runner、动作菜单。
- 行点击进详情；动作菜单：复制指纹、复制分支、打开 PR、reopen/requeue（按状态出现）。
- 服务端分页；每页 50；显示总数；空态区分"无数据"与"筛选无结果"。
- <768px 卡片化，保留严重度、状态、标题、时间与主行动。
- 相同 title 的多个指纹在详情页通过"相似问题"呈现，列表不强行聚合。

### 10.5 详情

布局：主列（时间线 + 证据）+ 侧栏（元数据 + 运行摘要 + 相似问题）。<1024px 单列。

头部：严重度、标题、状态、仓库、语言、指纹（复制）、次数、首现/最近、主行动（reopen/requeue）、PR 链接。

主列：

- **时间线**：状态迁移、首次/回归、PR、CI、配置/重排事件；历史上报按小时聚合；连续 `reported` 事件客户端折叠为「共 N 次」；默认限高（约 5 条）可「展开全部」，避免长历史把证据挤出首屏。
- **证据面板**：绑定**当前所选 run**（「第 N 次运行的证据」），与会话转录同源——选择历史 run 时证据跟随，杜绝"看 A 的会话、配 B 的证据"。字段：
  - 根因：所选 run 的 `root_cause`。
  - 验证：命令 + 输出（折叠、等宽、复制）。
  - 改动：`change_stat`、branch、commit（复制）。
  - CI：`ci_verdict`、PR 链接、head sha。
  - 会话：转录查看器；user/assistant/tool 分组；thinking 默认折叠；长输出截断可展开（注明全文在运行器会话文件）；分页含「首页 / 末页（最新）」；**所选 run 未完成时以 15s+退避轮询**，但只显示已发布的脱敏快照。修复结束并完成脱敏前显示等待说明；中断、发布失败或历史未发布的转录不回退读取原始日志（ADR-019）。
- **堆栈样本**：等宽、复制、保留换行（React 文本节点，不用 `dangerouslySetInnerHTML`）。

侧栏：

- **本页内容**：主列五个区块的锚点导航（时间线/证据/堆栈/运行记录/会话转录）。问题详情读取 `ci_watch`（state/最近检查/下次检查/错误）并显示一行“CI 持续观察”；页面只读，无手动推进按钮。watch 的前台等待与 serve 后台共用租约/持久计划，前台结束后持续推进仍需 serve；`head_changed` 表示原交付 head 已被替换、停止观察，不跟随新 head。
- 最近 run 摘要：状态、耗时、tokens、turns、provider/model、runner。
- 相似问题：同 title 的指纹列表与状态。
- 原始元数据：完整指纹、state_changed_at、owner runner。
- 无 run 时显示"等待 runner 领取"。

头部「返回」链接走浏览器历史（`navigate(-1)`），保留来源列表的筛选与页码；直接深链进入时回落到 `/issues`。详情页头部标注刷新节奏（每 15 秒，隐藏暂停，聚焦即刷）。

**Batch5 本地聚焦验证（父任务提供，手动 disabled 撤销修正后）**：web typecheck、lint、IssueObservations + IssueDetailPage **23 测试通过**、build 通过；`ts-export` **78 通过**（已知 serde 警告），生成文件 whitespace 修正后 TS 重新导出及 diff 检查通过。完整 web 套件未在 Batch5 重跑，也不代表本批 E2E/axe 或部署验证；其余证据与 Batch4 失败历史见 docs/07 §D。

### 10.6 运行器

- 汇总条：在线/总数、工作中、待命、配额待命、异常。
- runner 卡：id、repo、状态、心跳年龄、当前单/阶段、provider/model、配额进度、最后错误、service unit；`/runners` 不含 run 开始时间，运行用时推迟到 M5（与 run 详情一起展示）。
- 状态语义：
  - `启动中`：刚注册，按在线处理；
  - `待命`：队列空；
  - `配额待命`：准入/用量或 provider 等原因待命；UTC 新日不退款旧 pending，具体原因看 last_error；
  - `异常`：最近错误（预检/环境）；
  - `离线`：心跳超过 90s。
- 动作：查看当前单、重启 unit（二次确认，提示活动 run 影响）、复制 runner id。
- 同一 unit 承载多个 runner 时，重启会重启整个 unit；页面明确提示，建议一 runner 一 unit 或使用 systemd 模板。
- 一次性 `nuwa work`（不带 `--loop`）不常驻，运行结束后显示离线属预期，不算故障。
- 空态：给出 `nuwa work --runner-id …` 启动片段。

### 10.7 活动与审计

- 过滤：kind 多选、repo、fingerprint、时间范围、聚合开关。
- 行：时间、kind、问题单短指纹/标题、detail、repo、actor；`__config__` / `__system__` / `__runner__:` 前缀显示为系统标签。
- 审计视图：config_changed / config_migrated / restart_requested。
- 分页；空态说明。

### 10.8 设置

- 四个视图：`/settings/connection`（凭据、模型）、`/settings/execution`（runner）、`/settings/governance`（安全、事件与通知）、`/settings/environment`（服务编排、env 文件）；`/settings` 重定向到连接。一个视图只编辑本区字段，各自一个保存。
- 布局：标签列 + 面板。标签列明确是草稿/已保存候选预览，不是运行时事实，列将改变的键/文件行；另列保存状态与相关逐实例启动证据、适用非密钥实际值/来源。配置状态按整个输入版本判定，非按本区字段猜测；面板按 schema 渲染，宽屏两列。
- 保存模型：每个视图一个保存，按钮在页头右侧、仅脏时出现；只提交本区变更键。显示 changed/restart_required，但成功不表示激活；所有 schema 项需重启。各实例 active/stale/unknown 与 online/offline/unreported 分离，CLI 覆盖不随同命令重启消失。`restart_pending/effective_diff` 仅兼容保留，不驱动字段或全局生效提示；离开未保存视图统一确认。
- 密钥：已设置 + 末 4 位；"更换"后出现输入框；空值保持；连接视图提供 GitHub token 与模型配置探测。更改控制台令牌并重启会使当前会话失效，连接视图明确提示。
- 读取：env 文件路径、权限、未知键名、最近变更在环境视图只读展示；迁移提示保留。
- 服务动作位于 `/system`：版本/构建/uptime/DB/鉴权模式、unit 状态、GitHub 对账、重启与关于；另显示此 serve 的启动证据，runner 页面显示各自实例证据，不选最新 runner 为权威。设置保留相关实例与未上报 unit 的证据视图。重启对话框仍含活动 run/force 确认，恢复后轮询 `/health` 与 `/auth/me`，恢复可达不等于所有进程 revision 已激活。
- 仓库登记：设置页不再承载；项目台账提供"登记仓库"与"已登记 · 等待首个心跳"列表，项目工位编辑/取消登记；仓库内容仍只读。
- 关于：`/system` 底部。

### 10.9 通用状态

- 加载：骨架屏，不用全屏 spinner。
- 空：说明为什么为空 + 下一步（启动 runner、等待上报、清除筛选）。
- 错误：可重试；展示错误码与安全文案，不显示堆栈。
- 401：跳登录并保留 return URL。
- 离线：顶部横幅"无法连接 serve，数据可能过期"，自动重试。
- 所有写操作：pending、成功 toast、失败字段错误/全局错误。

### 10.10 架构图

- 侧栏「架构图」（`/architecture`）以同源 iframe 内嵌自包含交互视图 `/architecture.html`：archify 生成的单文件产物（缩放 / 路径追踪 / 引导章节 / 明暗切换），随 `web/public/` 进 dist、由 `nuwa serve` 的 rust-embed 装载；源规范在 `web/architecture/archify.json`，改图用 archify 重新生成后覆盖。
- CSP 例外仅此一路径：`serve.rs frame_policy_for` 对 `/architecture.html` 单独允许同源 frame（`X-Frame-Options: SAMEORIGIN`、`frame-ancestors 'self'`）与内联脚本/样式（单文件构建即内联）；其余路由保持 strict CSP + DENY，单元测试钉住。
- 命令面板 ⌘K 有「架构图」快捷入口；<1024px 时经抽屉主导航到达（底部四项导航不变）。

### 10.11 项目修复技能

- 路由 `/projects/:repo/skills`（项目工位「修复技能」卡进入）；数据来自 `GET /api/v1/projects/{repo}/skills`：内置技能 + 运行器 `repo_path` 下 `.nuwa/skills/*.md`。
- 只读：控制台不编辑目标仓文件；同名仓库技能覆盖内置版本，界面同时展示生效定义、被覆盖的内置版本（可切换显示）、白名单与解析告警。
- 每条技能展示 `name@version`、来源、语言/命中词、正文（`<details>`，20,000 字符上限提示）。`nuwa check` 是写入前的校验门。

### 10.12 项目修复记忆

- 路由 `/projects/:repo/memory`（项目工位「修复记忆」卡进入）；数据来自 `GET /api/v1/projects/{repo}/memory?limit=&offset=`，按 `recorded_at` 倒序，展示问题单标题/状态、根因、改动、commit/PR 与时间来源。
- 列表响应为 `data/total/limit/offset`（默认 20、最大 100）；每条除了原有字段，新增 `evidence_valid`、`verification_source`、`revoked_at_ms`（可空）、`revocation_reason`（可空），`disabled` 单独表示手动停用。展示来源优先选择有效证据，否则展示最新无效证据；台账不是逐条完整证据历史。
- 所有者动作：`PATCH .../memory/{fp}` 仅设置 `disabled`；停用保留来源、下轮不再注入，启用只清除手动停用，**不恢复已撤销证据，不让 legacy_unknown 生效**，自动写入也不清除此偏好。`DELETE .../memory/{fp}` 同事务删除摘要及关联证据/tombstone；保留撤销记录应使用停用。两者均要求 CSRF，并写 `memory_updated`/`memory_deleted` owner 审计事件。
- 分别显示「未停用/已停用」与「证据有效/证据未验证/证据已撤销/证据无效」，附来源、撤销时间/原因和「可用于/不用于后续提示」；筛选为全部/生效中/已停用/证据无效（作用于当前页），生效中要求有效、未撤销且未手动停用。启用无效记录的反馈明确只清除了人工偏好。记忆是提示参考，不是权威。
- 验证门后的 PR 记忆由同 SHA 的 green+open/merged 观察发布；closed/head_changed 不发布，红灯撤销精确 CI 来源并保留 tombstone。branch-only 的 `local_verification` 来源绑定 run；独立来源/其他提交不被旧 CI 结果一并抹除。普通摘要裁剪不删证据，迟到 green 不复活已撤销来源；来源精确性见 §7.9。
- Batch5 运行期可信回归按匹配 repo/fingerprint/完整 release SHA 撤销证据，要求明确环境且采集时间有效、晚于证据 recorded_at；**手动 disabled 不阻止证据失效**，启用仍不复活，不波及独立提交。来源授信与 delayed/duplicate/muted 排除规则见 §7.11，不把该撤销显示成部署/恢复结论。
- 每仓保留最近 50 条未停用摘要、停用摘要另保留；注入最多最近 3 条同仓其他问题单的有效且未撤销来源，排除当前问题单与手动停用。迁移旧记忆 `legacy_unknown` 可见但不可注入，重新启用不能补成验证证据。
- **Batch2 已提供的聚焦结果（本次文档更新未重跑）**：Store `cargo test -p shanhaijing --offline` **148 通过**；`cargo clippy -p nuwa -p shanhaijing --all-targets --no-deps --offline -- -D warnings` 通过；Nuwa `ci` 过滤 **50 通过、371 filtered**（最终 summary 修正前，不是修正后复测）；`export_bindings` **72 通过**；`npm.cmd run typecheck` 通过；memory 页面 **6 通过**。不是完整 Nuwa/workspace/web 或 lint/build/E2E/axe 通过的声明，未执行生产迁移/部署、真实 GitHub/API 或付费模型测试。

### 10.13 修复基准

- 侧栏「基准」（`/benchmarks`）与 `/benchmarks/:id` 只读展示 `benchmark_runs`/`benchmark_results`；执行在 CLI/CI（`nuwa benchmark run`），serve 不启动模型循环。
- 列表：最近通过率、误报率、交付门通过率、成本（tokens/turns/耗时）与通过率趋势；运行表可按模式/状态筛选；场景目录标注“应修复/负对照”。
- 详情：逐场景展示 `repaired`、`claimed_fixed`、`delivery_ok`、与预期是否一致；误报单独标红，负对照被交付门拦截时给出“门禁正确拦截”说明；可跳转上一次运行做对比。
- `decision` 事件的原始 JSON 在活动页与问题时间线可展开查看（技能选择、上下文预算、交付/CI 证据），并支持复制。

## 11 · 视觉系统

### 11.1 令牌

| 令牌 | 深色 | 浅色 |
|---|---|---|
| `--bg` | `#0A0D14` | `#F6F7FB` |
| `--surface` | `#111624` | `#FFFFFF` |
| `--raised` | `#161D2E` | `#F0F2F8` |
| `--border` | `#232B3D` | `#E2E6EF` |
| `--border-strong` | `#303A50` | `#CBD3E1` |
| `--text` | `#E9EEF7` | `#131A26` |
| `--text-secondary` | `#A5B1C6` | `#4E5B70` |
| `--text-muted` | `#7D8AA3` | `#5F6C82` |
| `--accent` | `#7C9CFF` | `#3D5BD9` |
| `--info` | `#62B6FF` | `#1F6FD0` |
| `--success` | `#3DDC97` | `#0E8A5F` |
| `--warning` | `#F2B84B` | `#9A6700` |
| `--danger` | `#FF6B6B` | `#C62828` |

- 主题通过 `<html data-theme="dark|light">` 切换；`theme-init.js` 在首屏前读取 localStorage，避免闪烁；无系统偏好时默认深色。
- 语义色只用于状态/严重度/反馈，不用于普通装饰。

### 11.2 严重度与状态

**五色石（严重度）**：

| 严重度 | 石色 | 说明 |
|---|---|---|
| critical | 朱红 `#F06565` | 进程崩溃/核心链路 |
| high | 赭橙 `#E8873A` | 高频错误 |
| medium | 金 `#E9C46A` | 一般错误 |
| low | 青玉 `#52D3A8` | 轻微/噪音 |
| unknown | 紫灰 `#A98BFF` | 未分级 |

**状态**：new 青玉、triggered 金、fixing 天蓝、pr_open 紫、merged 绿、rejected 红、escalated 橙红、ignored 灰。浅色主题下 escalated 用红（`#B91C1C`）而非橙，与 high 赭橙石拉开色距——attention 卡会把两者并排渲染。

- 严重度与状态都使用"图标/形状 + 文本 + 颜色"三通道；禁止只用颜色。StateBadge 为每个状态配专属图标（merged 用 GitMerge 等），使"已合并绿"与"CI 通过绿"在形状上分流。
- 颜色对比度满足 WCAG AA（正文 ≥ 4.5:1，大字号/图形 ≥ 3:1）。

### 11.3 字体与排版

- UI：自托管 Inter Variable（woff2）；中文回退 `"PingFang SC", "Microsoft YaHei", sans-serif`。
- 数据/代码：`"JetBrains Mono", ui-monospace, monospace`；栈尾含 CJK 回退（PingFang SC / Microsoft YaHei），避免等宽上下文里的中文（如"45 秒"、"未归属"）漂移到任意的系统字体；指纹、commit、token、时间数字使用。
- 字号：12/13/14/16/20/24/32；行高 1.4–1.6；标题字重 600。
- 数字 `font-variant-numeric: tabular-nums`，避免跳动。

### 11.4 组件与布局

- 间距基线 4px；圆角 8px（卡片/输入）、12px（模态）；边框 1px。
- 阴影仅在浮层使用；主界面靠边框与层级色区分。
- 内容最大宽 1440px；布局用语义化自适应网格（2/3/6 列按断点），不引入固定 12 列系统；卡片间距 12px（gap-3）。
- 组件清单：AppShell、HealthStrip、PipelineFunnel、AttentionCard、RunPhaseStepper、IssueTable、StateBadge、SeverityStone、Timeline、EvidencePanel、TranscriptViewer、RunnerCard、TrendChart、SettingsSection、SecretField、ConfirmDialog、Toast、EmptyState、Skeleton、ErrorState。
- 不引入第三方组件库；组件以 props 明确状态，不隐藏副作用。

### 11.5 动效

- 120–180ms，`ease-out`；仅用于层级变化、toast、抽屉、阶段推进。
- 不自动播放装饰动画；`prefers-reduced-motion: reduce` 时关闭位移与淡入。
- 轮询更新不闪烁：数字变化用轻微高亮（`FlashOnChange` 组件，`nuwa-flash` 动画复用 `--motion-*` 令牌），不整块重绘；运行阶段推进（PhaseStepper）有颜色过渡。

### 11.6 无障碍

- 语义化：`nav/main/table/thead`；按钮用 `button`，链接用 `a`。
- 所有表单 label + `aria-describedby` 错误文本；错误 `aria-live`。
- 焦点可见环 2px accent；Tab 顺序合理；模态焦点陷阱与 Esc 关闭。
- 表格可键盘滚动；图表提供文本摘要/表格替代。
- 触控目标 ≥ 44×44px；移动端不依赖 hover。
- 颜色不作为唯一信息通道。

### 11.7 响应式

| 断点 | 行为 |
|---|---|
| ≥1440（`2xl`，经 `--breakpoint-2xl: 90rem` 覆写） | 详情双列；attention 三列 |
| 1024–1439 | 详情双列；侧栏固定（232px） |
| 768–1023 | 单列；导航抽屉；表格保留但隐藏次要列 |
| <768 | 卡片列表；底部导航；健康条横向滚动；详情单列 |

## 12 · 交互与刷新

- TanStack Query：
  - overview/runners 10s；issues/detail 15s；events 30s；trends 60s。
  - 标签页隐藏暂停轮询，重新可见立即刷新。
  - 写操作后 invalidate 相关 key；不手写全局缓存。
- 轮询失败：指数退避（10s → 20s → 40s，上限 60s），恢复后重置；顶部离线横幅。
- 全局搜索：⌘K / Ctrl+K 打开命令面板，输入标题/指纹，**↑↓ 选择、Enter 打开**；结果尾部固定「在问题单中查看全部结果」出口（`/issues?q=`）；空查询时展示 4 条静态命令（需要你处理 / 卡单问题 / 运行器 / 配置审计）；底部标注快捷键。
- `/` 聚焦当前页搜索/首个筛选框（问题单页与活动页；模态打开时让位）；Esc 关闭弹层/清除焦点。
- 复制：指纹、commit、分支名、PR 链接；复制成功 toast。
- 确认：reopen 不需确认（可逆）；requeue、重启 unit、force restart 必须确认并说明影响；确认框动作 in-flight 时焦点保持在对话框内并播报「正在处理」。
- 表单离开未保存：设置页提示确认。
- 所有交互可用键盘完成。
- 状态化 URL：问题单/活动筛选之外，总览趋势的 range 也写入 `?range=`（默认 14d 不落参）。

## 13 · 配置 schema 与治理

### 13.1 规范键

当前 schema 29 键全部 `requires_restart=true`（含只读路径项）；内部 `NUWA_CONFIG_REVISION` 不属于可编辑 schema。下表是保存默认值，不替代各进程实际解析/来源：zai 默认 `glm-5.3-flash` 与 coding endpoint；Anthropic 缺省 catalog 首项及其 base，显式未知模型报错；faux 从实际离线 provider 取 model/base。serve 的 TTL、sync、retention、stuck、unit 等在真实启动路径解析/限幅并标 `default/derived`，不从保存预览猜测。

| key | 分组 | 类型 | 默认 | scope | 密钥 | 校验/说明 |
|---|---|---|---|---|---|---|
| `NUWA_GITHUB_TOKEN` | 凭据 | secret | — | both | 是 | 非空；GitHub 细粒度 PAT |
| `ZAI_API_KEY` | 凭据 | secret | — | work | 是 | 智谱 Key |
| `ANTHROPIC_API_KEY` | 凭据 | secret | — | work | 是 | v2 设置页缺失，本版补上 |
| `NUWA_INGEST_TOKEN` | 凭据 | secret | — | serve | 是 | 空 = 本地模式 |
| `NUWA_UI_TOKEN` | 凭据 | secret | — | serve | 是 | 独立控制台令牌，不回退上报令牌；非回环监听缺失则拒绝启动 |
| `NUWA_WEBHOOK_URL` | 运维 | url | 空 | serve | 否 | 状态 webhook 地址 |
| `NUWA_WEBHOOK_SECRET` | 运维 | secret | — | serve | 是 | HMAC 签名密钥 |
| `NUWA_WEBHOOK_EVENTS` | 运维 | csv | schema 事件列表 | serve | 否 | 启动解析默认订阅另含 runner_error，以快照实际值为准 |
| `NUWA_PROVIDER` | 模型 | enum | `anthropic` | work | 否 | `zai|anthropic|faux` |
| `NUWA_MODEL` | 模型 | string | 空 | work | 否 | 由 provider 决定 |
| `NUWA_BASE_URL` | 模型 | url | 空 | work | 否 | http/https；zai 可覆盖 |
| `NUWA_PUBLIC_BASE_URL` | 模型 | url | 空 | work | 否 | PR 中的控制台链接，空则省略 |
| `NUWA_INTERVAL` | Runner | int | `30` | work | 否 | 1–86400 秒 |
| `NUWA_CI_TIMEOUT` | Runner | int | `600` | work | 否 | 1–86400 秒 |
| `NUWA_RECOVERY_WINDOW_DAYS` | int | 7 | 1–90 | serve | 恢复判定窗口（天） |
| `NUWA_SYNC_INTERVAL` | 运维 | int | `600` | serve | 否 | 60–86400 秒 |
| `NUWA_DAILY_PR_LIMIT` | Runner | int | `5` | work | 否 | 1–100 |
| `NUWA_MAX_TURNS` | Runner | int | `30` | work | 否 | 1–1000 |
| `NUWA_MAX_TOKENS` | Runner | int | `1500000` | work | 否 | 1–100000000 |
| `NUWA_DAILY_TOKEN_LIMIT` | Runner | int | `5000000` | work | 否 | 1–1000000000 |
| `NUWA_MONTHLY_TOKEN_LIMIT` | Runner | int | `50000000` | work | 否 | 滚动 30 天，1–10000000000 |
| `NUWA_RUNNER_ID` | Runner | string | `host:repo` | work | 否 | `[A-Za-z0-9._:-]`，≤128 |
| `NUWA_SERVICE_UNIT` | Runner | string | `nuwa-work` | work | 否 | systemd unit 白名单 |
| `NUWA_SERVE_UNIT` | 服务 | string | `nuwa-serve` | serve | 否 | 白名单 |
| `NUWA_RUNNER_UNITS` | 服务 | csv | `nuwa-work` | serve | 否 | 逗号分隔、逐个白名单 |
| `NUWA_COOKIE_SECURE` | 安全 | enum | `auto` | serve | 否 | `auto|always|never`；auto 依赖可信 `X-Forwarded-Proto`，直接 HTTP 部署不会设 Secure |
| `NUWA_SESSION_TTL_SECS` | 安全 | int | `86400` | serve | 否 | 300–2592000 |
| `NUWA_STUCK_AFTER_SECS` | 运维 | int | `300` | serve | 否 | 60–86400 |
| `NUWA_EVENT_RETENTION_DAYS` | 运维 | int | `90` | serve | 否 | 1–3650 |
| `NUWA_ENV_FILE` | 高级 | path | `/opt/nuwa/nuwa.env` | both | 否 | 只读展示；改动需重启 |

> 数据库路径仍由 `--db` 传入；`/system` 展示实际路径，设置环境视图只读展示 env 文件路径，不提供编辑，避免路径注入与热切换复杂度。

### 13.2 读取、迁移与写回

- 解析：逐行 `KEY=VALUE`；忽略空行与以 `#` 开头的整行；不在值内解析注释；保留未知键与注释。
- 保存迁移已知小写键，大写重复优先；保留顺序、注释、未知键，更新既有行/追加新行。变更与迁移键以 `config_changed` 逐键审计，仅 detail=key。独立 `migrate-env` 会重排文件、写前备份；serve 启动保留兼容调用，work 不迁移。
- **手工/迁移来源契约**：所有者 out-of-band 编辑必须移除/使 `NUWA_CONFIG_REVISION` 失效，再非空 PUT 建立新版本。保留 marker 的人工编辑不能被认证或可靠检测；这是 owner-controlled 来源约定，不是密码学证明，随机 UUID 不是内容/密钥 hash。`migrate-env` 只有实际重写才移除 marker，无改写保持不变；它不参加保存事务，须停写离线运行，**不得并发设置保存**，启动兼容迁移也须遵守此维护窗口。
- 写回先整体校验，失败不改文件；空密钥保持。全部 schema 项需重启；保存不改启动 env_store、Secrets、live auth/会话。文件及 `.bak` 均以受保护同目录 tempfile 写入、sync、persist 原子替换，Windows 不再直接截断写；Unix 首个敏感字节前设置 0600，Windows ACL 由所有者配置，权限提示仍 n/a。
- `BEGIN IMMEDIATE` 跨 Store/进程串行化同 DB 协作保存，GET values/revision 共享事务快照；文件与 DB commit 不原子，替换后失败/任务结果不明返回 `config_save_indeterminate`，先重新 GET 复核而非盲目回滚，mismatch 为 unknown。
- 非空成功 PUT 可采用 unversioned/不一致文件，即使无值变更也新建 revision；一致无变更/迁移的 no-op 保留 revision，空 PUT 不制造版本。文件缺失可创建，但创建/保存不证明任何进程已经加载。
- 启动证明与三轴状态以 §7.10 为准；不能从最近 config_changed、旧 `effective_diff` 或最新 runner 推导激活。显式 CLI 覆盖可保留 loaded input revision，但实际值仍标 cli，重启不抹除覆盖。更改 UI token 后保存不影响当前鉴权，重启 serve 才切换；每次 serve 重启旧会话均失效。

### 13.3 重启编排

- serve 重启自身 + `NUWA_RUNNER_UNITS` 中的 work units。
- 使用 `systemd-run --on-active=2 systemctl restart <unit...>`，确保 HTTP 响应先返回。
- 进程内互斥（`/settings/restart` 与 `/runners/{id}/restart` 共用）：已有重启在编排 → 409，审计与子进程都不发生。
- 活动 run 检查：`runs.finished_at IS NULL`；有则默认 409，前端展示列表并要求 force。
- 命令执行使用参数数组；unit 名白名单 `[A-Za-z0-9@._:-]` 且不得以 `-` 开头，缺失/非法返回 422；非 systemd、helper 3s 超时（kill）返回 501 并提示手动命令。
- 重启前写 `restart_requested` 审计；重启后进程启动时间/会话密钥自然更新。
- `systemctl is-active` 同样有 3s 预算，超时/不可用显示 `n/a`，不阻塞 `/system`。

## 14 · 实施计划

### M0 · 线上 P0 热修（独立 patch，先于大版本）

- 转义 `state_note`（或移除拼接），消除反射 XSS。
- `reopen` 接受 `rejected` 与 `escalated`，成功后清冷却（与 `nuwa reopen` CLI 对齐）。
- `settings.rs` 改用大写键并在启动时迁移历史小写键；修复数字项读空。
- 配额检查前先写心跳（旧 UI 可立即看到活性）；待命语义由后续版本显式化。
- 旧 POST 增加 Origin/Referer 同源校验（过渡缓解；v3 用完整 CSRF）。
- 补测试；clippy/test 全绿；生产冒烟。

退出标准：旧控制台在现有功能下无已知 P0；生产验证通过。

### M1 · 数据与遥测

- `migration.rs` + v1 schema + WAL/busy_timeout；v0 fixture 迁移测试。
- Store 新方法；`report_signal` 写 `signal_daily`，停止 dedup 事件。
- work：runner 身份、注册、后台心跳、run 生命周期、进度回调、interrupted 标记、预检错误上报、配额待命状态。
- `repair::RepairReport` 增加 session_dir；`DeliverReport` 增加验证输出/diff stat；遥测 best-effort。
- 双写旧 `heartbeat` 表（v0.2.x 回滚保护）。

退出标准：真实 work 在临时库产生 runners/runs/signal_daily；崩溃后可观察到 interrupted run。

### M2 · API 与会话

- `session.rs`（HMAC、CSRF、限速）、`serve.rs` 路由、`web.rs` 静态资源。
- `/api/v1` 全部端点 + 统一错误 + 请求日志。
- settings schema/read/write/test/restart；env 迁移。
- Rust 集成测试（temp DB + oneshot）；安全用例。

退出标准：API 契约测试全绿；安全探针通过；设置写回大写键。

### M3 · 前端骨架

- Vite/React/TS/Tailwind 令牌、路由、登录、Query、API client、AppShell、健康条、基础组件。
- 暗/亮主题、登录/退出、401 拦截、离线横幅。
- Vitest + MSW 基础测试。

退出标准：本地可登录；空态页面渲染；主题切换与 401 跳转正确。

### M4 · 只读页面

- 总览、问题单、详情（时间线/证据/转录）、运行器、活动、趋势。
- 响应式与空/错态；搜索/筛选/分页。
- 用生产 DB 副本完成 UAT 与截图。

退出标准：四个打开时刻均可在新控制台完成；无旧页依赖。

### M5 · 动作与设置

- reopen/requeue/sync、runner 重启、设置保存/测试/重启编排。
- 确认对话框、toast、字段错误、审计展示。
- 端到端测试（Playwright）。

退出标准：所有写操作有鉴权、CSRF、确认与审计；活动 run 重启保护生效。

### M6 · 加固与切流

- 无障碍、浅色主题打磨、性能、转录大文件、保留清理。
- 文档/ADR 更新；删除旧 `ui.rs`/旧路由；版本 0.2.0。
- 生产库副本演练 + 部署 + 回滚演练。

退出标准：第 15 节验收全过；生产冒烟与回滚演练完成。

## 15 · 测试与验收

### 15.1 Rust

- 迁移：v0 fixture → v1；列、回填、索引、幂等；WAL/busy_timeout 生效。
- 会话：签名/过期/篡改/轮换；本地模式；CSRF 缺失/错误/跨源；限速。
- API：筛选/排序/分页、attention 排序、stuck 判定、reopen/requeue 状态约束、401/409/422/429。
- 设置：保留旧迁移/注释/未知键/密钥不回显测试；Batch3 覆盖跨 Store 保存、无值变更采用文件/一致 no-op、提交不明、GET values/revision 同快照、精确启动输入/CLI 来源、pool 共享进程与独立租约实例、旧代际拒写及候选无 live fallback。legacy effective_diff 只验证兼容，不作为激活权威；已执行结果时点见 docs/07 §D，不把测试清单当作通过声明。
- 遥测：runner 心跳、run 阶段、interrupted、signal_daily 累加、配额待命。
- Batch5 检查范围：schema v13 增量/失败回滚与不伪造历史，元数据字节限制/不反射错误，HTTP 鉴权及 payload 不能授信、CLI 所有者确认，迟到严格边界、有限去重/冲突与每回执计数、逐回执事务及运行期部分接收、按接收时间保留、disabled 下仍撤销精确版本证据；API/UI 回执及部署/恢复 unknown。修正后本地聚焦验证完成，实际结果见 docs/07 §D 与 §10.5；此清单不扩大为完整 workspace/web 或平台验证通过声明。
- Batch6 检查范围：跨连接最后槽位竞争、claim 旧代际拒写/接管、跨午夜/无 TTL 退款、supersede 转移、同 repo + PR URL 归并/完成回滚、v14 迁移/回滚与未知创建时间；真实交付 prepush/final gates/响应丢失/postpush 证据；失败 work/独立 fix 用量、token 边界/单调性；API/UI 槽位与历史观察分离。仅有的早期 Store/quota 结果见 §7.12，delivery 42 项及最终检查待确认，测试清单不等于通过。
- 转录：未知记录忽略、截断、分页、路径不可由客户端控制。
- 静态：SPA fallback、缓存头、安全头、API 404 不被 index.html 吞掉。
- 保留既有测试；新增预计 30+。

### 15.2 前端

- Vitest + Testing Library + MSW：
  - 登录成功/失败/限速；
  - 健康条与 runner 状态语义；
  - 漏斗筛选与 URL 同步；
  - 列表排序/分页/空态；
  - reopen/requeue 确认与 pending；
  - 设置字段校验、密钥掩码、重启保护；
  - 主题切换与 401 跳转。
- Playwright 冒烟（本地/发布前）：种子临时 DB + env；登录 → 总览 → 详情 → reopen → 设置保存（不重启）→ 三档宽度截图。
- axe：登录、总览、问题单、详情、设置无严重问题。

### 15.3 人工 UAT

- 生产 DB 副本：四类打开时刻、卡单重排、reopen、转录、趋势、双主题、390/1024/1440。
- 安全探针：XSS payload 无效；无会话 401；无 CSRF 403；错误令牌限速 429；Cookie 属性；CSP/安全头；密钥不出现。
- 性能：5,000 条 issues 下列表 p95 < 300ms、总览 < 200ms（本机基线）。

### 15.4 Definition of Done

- 四个优先方向均可演示。
- `cargo clippy --no-deps -p nuwa -p shanhaijing --all-targets -- -D warnings` 零警告；`cargo test --workspace` 全绿（已知 Windows vendored 失败除外）。
- `npm run typecheck && npm run lint && npm test && npm run build` 全绿。
- 安全清单全过；生产部署冒烟通过；回滚步骤演练。
- docs/09（本文）、docs/04 ADR-009、docs/08、docs/07、README、AGENTS 同步。

## 16 · CI、发布、部署与回滚

**切流状态（2026-10-18，0.2.0）**：旧服务端渲染控制台已移除（`ui.rs` 删除、Basic 鉴权移除、全站严格 CSP）。`/` 是唯一控制台；`/ui*` 308 到 `/`，`/issue/{fp}` 308 到 `/issues/{fp}`，`/settings/*` 是 SPA 设置四区（`/settings` 重定向到连接），`/system` 是服务页；`/ingest` 与 `/health` 不变。crate 版本已升至 0.2.0；发布（tag/push/部署）仍需所有者明确批准。

### 16.1 CI

- `ci.yml` 增加 `web` job：Node 24 → `npm ci` → `npm run typecheck` → `npm run lint` → `npm test` → `npm run build`。
- 保留 rust/go job；rust 仍只对自建 crate 零警告，并执行需求—设计—实现追溯校验。
- 可选：main 分支 Playwright 冒烟 job；发布前本地必须跑通。

### 16.2 Release

- `release.yml` 两个平台都先完成前端 typecheck/lint/test/build，以及自建 crate fmt/Clippy 和全 workspace 串行测试，再执行 `cargo build --release`；任一失败都不会产出 Release。Windows 仅跳过 `AGENTS.md` 已登记的上游预存失败 `os_cancel_interrupts_even_when_timeout_is_set`，其他失败仍阻断发布。
- 注入构建 commit（`NUWA_BUILD_COMMIT`）；`/api/v1/system` 展示。
- 产物仍是单文件；`web/dist` 除 `.gitkeep` 外不入库。

### 16.3 部署

1. 低峰停 `nuwa-serve`、`nuwa-work`；备份 `shanhaijing.db`（含 `-wal`/`-shm`）与 `nuwa.env`；保留 `nuwa.prev`。
2. 替换二进制；先启 serve（自动迁移），再启 work（注册 runner）。
3. 冒烟：登录、总览、详情、运行器、设置只读、安全头、`/health`。
4. 观察首个心跳、runner 注册、旧单展示、趋势空桶。
5. 不做无关配置写入；如需验证保存，先记录原值并保存等值。

### 16.4 回滚

1. 停服务；换回 `nuwa.prev`；必要时恢复 DB/env 备份。
2. 启动；旧 UI 可用（双写 heartbeat 保证活性可见）。
3. 记录回滚原因到 docs/07；修复后重新走发布。

## 17 · 风险与对策

| 风险 | 对策 |
|---|---|
| 一次性切流回归面大 | 生产库副本演练、逐页验收、M0 热修、旧二进制/DB 备份、低峰部署 |
| Node 构建进入发布链 | 锁定 Node 24 + lockfile；双平台先验证嵌入；前端构建失败阻止发布 |
| SQLite 多进程写竞争 | WAL + busy_timeout；心跳短事务；serve/work 并发压力测试 |
| 迁移损坏数据 | user_version 有序迁移、幂等、fixture 测试、停服备份；只增不删 |
| 遥测拖累修复主链 | 全部 best-effort；失败仅日志；不阻断 repair/deliver |
| 卡单误判 | owner 心跳 + state_changed_at 双条件；只提示不自动重排；force 显式 |
| 会话/CSRF 新漏洞 | 常量时间比较、限速、SameSite+双提交+同源、CSP、安全用例进 CI |
| 转录体积/路径风险 | 服务端派生 session_dir、解析白名单、截断/分页、从不接受客户端路径 |
| 重启打断修复 | 活动 run 检查、force 确认、审计；重启后 interrupted + 人工 requeue |
| 多 runner 配置漂移 | 心跳上报实际生效配置；设置页显示 file vs runtime |
| 浅色主题可读性 | 令牌级对比度检查 + axe + 三档截图 |

## 18 · 明确不做

- 多仓库并发池与 runner 镜像矩阵（docs/07 A-3 后半）。
- GitHub OAuth、PR 审查/合并/CI 重跑。
- 多用户、RBAC、第三方 SaaS。
- 指标采集、告警路由、Prometheus。
- 仓库在线注册、在线编辑指令文件。
- SSE/WebSocket、CSV 导出、批量操作、移动原生 App。

## 19 · 后续候选（不在本次范围）

- 多仓库并发池与 runner 调度。
- GitHub OAuth 与更细的审计主体。
- 仓库在线注册/指令文件校验。
- 通知渠道（邮件/IM）与升级提醒。
- 修复质量趋势（按仓库/模型/严重度的成功率与成本）。
- SSE 实时更新（若轮询成为瓶颈）。

## 20 · 文档同步清单

- 本文（docs/09）替代 v2；docs/04 增加 ADR-009。
- docs/08 更新控制台入口、登录方式、前端本地开发、部署/回滚。
- docs/07 §D 记录实施进度与验收证据。
- README 更新控制台截图/入口与"单二进制含前端"说明。
- AGENTS.md 命令区增加前端 typecheck/lint/test/build；硬规则补充"前端产物不提交、release 先构建前端"。
- `.gitignore` 增加 `web/node_modules/`、`web/dist/*`（保留 `.gitkeep`）；`.github/workflows` 更新 CI/release。

## 21 · 项目维度重构（2026-10-20）

### 21.1 动因

v3 的实现把「仓库」做成了**字段**（表格里的一列、卡片里的一行小字），而不是**轴**：

- 后端早就支持 `GET /overview?repo=`、`GET /metrics/trends?repo=`，前端 hook 也预留了 `repo` 参数，但**没有任何调用方传过它**。
- 导航里没有项目入口；三个待处理卡片分属三个仓库却等重，运营者要读卡片角落的仓库名才能判断"哪个项目在恶化"。
- 通篇是等重圆角卡片 + 同款胶囊健康条，看不出"这一件才需要做"。

项目是自愈系统的**工作台**：一个仓库 = 一个 runner + 一个队列 + 一份配额 + 一条修复历史。控制台应按项目组织。

### 21.2 新信息架构

```
┌ 左栏 铭牌栏 ────────┬ 顶栏：标题 / 面包屑 / ⌘K / 主题 ┐
│ 项目                 │ 状态条：全部项目 │ 需处理 4 │ 队列 0 │ 运行中 1 │ 在线 0/3 │ 今日 PR 0 │
│  ◆ shop        1    ├───────────────────────────────────────────────────┤
│  ◆ worker      1    │ /projects            项目台账（跨项目分诊表）        │
│  ◆ ledger      1    │ /projects/:repo      项目工位（该项目的全部读数）      │
│  ○ inference         │ /                    总览（项目分诊 + 待处理 + 健康）  │
├──────────────────────┤ /issues /events /runners   ?repo= 作用域联动        │
│ 总览 问题单 运行器    │                                                    │
│ 活动 设置             │                                                    │
└──────────────────────┴───────────────────────────────────────────────────┘
```

- **铭牌栏**是主导航：每个项目一行 = 五色石（最严重未闭环的严重度）+ 名称 + 全身份（mono）+ 需要你处理的数量。激活的项目带一道窑火色左标。
- **状态条**取代原来的六个胶囊：一条读数行，随当前项目作用域变化（项目页显示该项目，全局页显示全部）。
- **项目台账** `/projects`：跨项目分诊表（需处理 / 队列 / 运行中 / PR 待合并 / 运行器 / 今日 PR / CI 24h / 最近信号），按"需要你处理的数量"排序。
- **项目工位** `/projects/:repo`：项目铭牌头 + 八个读数（需处理/队列/运行中/PR 待合并/今日 PR/CI 红/上报 24h/tokens 24h）+ 该项目的待处理、问题单、活动、运行器、交付质量与 14 天趋势；铭牌头右侧是登记操作（编辑登记 / 取消登记 / 登记此项目），右栏「仓库内容」卡片只读展示目标仓配置（见 §21.6）。
- **⌘K** 同时搜项目与问题单，项目命中排在前面。
- 移动端底部导航把"活动"换成"项目"。

### 21.3 新端点

`GET /api/v1/projects` →

```json
{ "data": [ {
  "repo": "example.com/acme/worker", "name": null, "url": null, "description": null,
  "registered": false,
  "states": { "new": 0, "triggered": 0, "fixing": 1, "pr_open": 0, "merged": 0,
              "rejected": 0, "escalated": 0, "ignored": 0 },
  "attention": 1, "worst_severity": "critical",
  "queued": 0, "running": 1, "pr_open": 0, "escalated": 0, "ignored": 0,
  "merged": 0, "rejected": 0,
  "runners": 1, "runners_online": 1, "prs_today": 0, "pr_slots_today": 1, "pr_limit": 5,
  "ci_green": 0, "ci_red": 0, "reports_24h": 22, "tokens_24h": 0,
  "last_signal_ms": 0, "last_delivery_ms": null, "last_pr_url": null
} ] }
```

排序：需处理 → 运行中 → 队列 → 最近信号 → 仓库名。

Batch6 的 `pr_slots_today` 是准入进度；`prs_today` 仍为创建/历史本地观察，`pr_limit` 仅各 runner 上报值的观测最大值，不是统一限额。项目 UI 明示分母来源及进程策略可能不同（§8.6）。

### 21.4 视觉系统调整

- **主色**从通用靛蓝换成**窑火色**（dark `#ff9a52` / light `#b8470c`）：女娲是"炼石补天"，控制台的强调色是炉火。强调色只出现在激活态、主操作、焦点环与趋势柱。
- **台账面**（`.ledger`）取代卡片堆：发丝线行、等宽数字（`.ledger__num`，tabular-nums）、无阴影。需要你处理、健康磁贴、趋势都改为台账行。
- **铭牌**（`.nameplate`）是左栏项目行；激活项用一道 2px 窑火色左标。
- 严重度继续用五色石（形状 + 颜色 + 文字），状态色语义不变；二者不与强调色混用。

### 21.5 明确未做

- 不做项目注册向导、不在线编辑 `nuwa.repo.json`（仍只读）。
- 不做项目级权限/配额策略；`draft_first_n` 等仍由目标仓指令文件声明。
- 不做 SLO/容量视图；项目维度只呈现"修复流水线"读数。

### 21.6 项目页登记编辑（2026-10-21）

项目是轴，登记就是这条轴上的**展示身份**。2026-10-26 起设置页不再承载登记：台账提供"登记仓库"与"已登记 · 等待首个心跳"列表，项目工位编辑/取消登记，身份编辑始终在项目维度。

**入口**：项目工位铭牌头右侧。

| 项目状态 | 操作 | 语义 |
|---|---|---|
| 已登记 | 编辑登记 / 取消登记 | 改 name / url / description；或删掉控制台这一行 |
| 未登记 | 登记此项目 | 给已上报信号的项目补一条登记 |

- **身份锁定**：项目已存在（它上报过信号），登记时标识只读展示（`lockIdentity`），不许改写成"另一个项目"；这与台账"登记仓库"可自由填写标识的行为不同。
- **取消登记**走确认对话框，文案写明影响面：**只删控制台登记行**，不停止 runner、不修改目标仓 `nuwa.repo.json`，仓库内容（failing_check / forbidden_paths / notes）保持不变。
- **仓库内容只读**：项目工位右栏新增「仓库内容」卡片，来源是 runner 心跳上报的 effective 配置（验证命令 / 复现命令 / 禁改路径数 / 最大尝试），卡片角标标「只读」并注明来自目标仓 `nuwa.repo.json`。控制台能改的只有展示身份，不能改的只有这一类——两者在同一个页面里说清楚。
- **共用一套表单**：登记表单与登记表 API 从 `features/settings` 迁到 `features/projects`（`registry.ts` + `RepoFormDialog.tsx`），台账、等待心跳列表与项目页用同一份数据与同一套校验；对话框支持 `title` / `submitLabel` 覆盖措辞（台账"登记仓库"、项目页"登记此项目"），避免一个对话框说两种话。
- 登记写入后同时失效 `repos` 与 `projects` 两个查询键：台账行的"未登记"标记与项目页的操作按钮立即跟着变。
