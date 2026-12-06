# 发布关联与恢复证据（Release Link & Recovery Evidence）设计

- 日期：2026-12-06
- 状态：已批准（用户确认：两者一起做；unknown 仍回弹并标注；recovered = release 门 + 观测机会；架构 A：同步关联 + 周期对账）
- 范围：`crates/shanhaijing`（状态机处置矩阵）、`crates/nuwa`（release_link/ingest/serve/api）、`web`（状态展示）、`scripts`（check-arch）、`docs/03|04|06|07|10`

## 1. 背景与目标

路线图第 ④ 项：怎样从“补丁被接受”走到“问题确实消失”。

现状缺陷：
- merged/rejected 的 issue 收到任何（可信时间）新信号即回弹 `new`——即使信号来自**尚未包含修复的旧 release**，造成误判回归、浪费修复预算。
- 无法区分 `fix_ineffective`（修复已部署仍复现）与 `fix_not_deployed`（上线未完成）。
- `deployment_status`/`recovery_status` 恒为 `unknown`；观测虽携带可信 `release_sha`、merged issue 有 `commit_sha`，但从未关联。

目标：
1. merged 处置矩阵：`release × fix commit` 祖先关系决定“回弹（已部署/未知）”或“不回弹（可证未部署）”。
2. serve 周期对账：以“同 repo+环境的其他可信观测”为观测机会，判定部署与恢复，写结构化事件证据。
3. API/UI/CLI 展示与导出真实 `deployment_status` / `recovery_status` 及证据。

非目标：不改变人工合并闸与 merged 终态；recovered 是旁路证据维度，不回写状态机；无部署/健康系统集成；不做运行时健康证明。

## 2. 处置矩阵（shanhaijing）

- `pub enum ReleaseRelation { Included, NotIncluded, Unknown }`（调用方算好传入；Store 不碰 git/网络）。
- `report_signal_attested(signal, now, source: Option<&str>, relation) -> ReportOutcome`；既有 `report_signal(_with_source)` 以 `Unknown` 委托，行为不变。
- 仅当**可信来源**（`source` 为 Some 且观察可信时间成立）且状态为 `Merged` 时 relation 生效（rejected 无修复 commit，不适用）：

| relation | 处置 | disposition | 事件 |
|---|---|---|---|
| `NotIncluded` | **不回弹**，occurrences+1 | `pre_deploy` | `deployment`：`fix_not_deployed env=<e> release=<r> fix=<c>` |
| `Included` | 回弹 `new`（今日路径） | `regression` | `state_changed`：`regression: fix deployed, issue reported again` |
| `Unknown`/不可信 | 回弹 `new`（今日路径） | `regression` | 既有 `regression: terminal issue reported again` |

- `ReportOutcome` 增加 `PreDeploy { fingerprint, occurrences }`；`Display` 一行文本供 CLI。

## 3. 关联判定 `release_link`（nuwa 新模块）

- `relation_via_api(slug, fix_sha, release_sha, token, base_url) -> ReleaseRelation`
  - 双方 40-hex + slug 形如 `owner/repo` 才调用；`GET {base}/repos/{slug}/compare/{release}...{fix}`。
  - `behind|identical → Included`；`ahead|diverged → NotIncluded`；超时/404/网络/畸形 → `Unknown`。
- `relation_with_checkout(repo_path, ..)`：两对象本地可达时 `git merge-base --is-ancestor fix release`（0→Included、1→NotIncluded、其它→API 兜底）。
- 触发：
  - **ingest CLI**（`--trust-observations`）：对 merged issue 同步判定（API only，5s 界限，无缓存）。
  - **serve 对账器**：进程内 TTL 1h 缓存（key = slug/fix/release）；有 runner `repo_path` 先试本地 git，再 API。
  - **HTTP ingest 不做网络判定**（其观测不授信，relation 恒 Unknown → 今日行为）。

## 4. 恢复对账 `release_link::reconcile`（serve 周期）

- 挂载：`spawn_reconciler` 在 `ci::reconcile_all` 成功后调用；复用 sync token 与 `sync_lock`；错误发 `sync_error` webhook。
- 对每个 `merged` 且 `commit_sha` 非空的 issue：
  1. 取 repo 维度、窗口 `W = NUWA_RECOVERY_WINDOW_DAYS`（默认 7，1–90）内的**可信**观测，按 environment 取最新 release（任意 fingerprint）。
  2. 逐 env 与 fix commit 关联：`Included` → 该 env `deployed`（deploy_at = 窗口内该 env 最早 Included 观测时间）；`NotIncluded` → `not_deployed`；`Unknown` → 不定。
  3. 事件（幂等：同 detail 摘要不重复写；kind `deployment`/`recovery`，actor `system`）：
     - 任一 env `not_deployed` → `deployment: fix_not_deployed env=… release=… fix=…`；
     - 全部活跃 env `deployed` 且窗口内每 env 机会 ≥1 且 merged 时刻 ≤ now−W → `recovery: recovered window=… envs=… fix=… sha256=…`；
     - 其余（有 deployed 但窗口未满/部分 unknown）→ `deployment: fix_deployed env=…`（记录已部署证据，不改状态）。
  4. 窗口内无可信活动 → 不判定。
- 本指纹沉默由状态机不变量保证：任何可信 Included 复发都会回弹，未回弹即无此类观测；NotIncluded 复发会体现为对应 env 的 `not_deployed`。

## 5. 曝光面

- API 详情派生（读 `timeline` 中最新 `deployment`/`recovery` 事件）：
  - `deployment_status`：`deployed | not_deployed | unknown`（混合 env 时 not_deployed 优先）。
  - `recovery_status`：`recovered | observing | unknown`。
  - 无事件时保持 `unknown`（既有断言不变）。
- UI：IssueObservations 状态行展示真实值与证据摘要；`eventKinds` 增加 deployment/recovery 标签。
- CLI：`nuwa evidence --issue <fp>` 输出追加 `deployment`/`recovery` 事件证据对象（复用只读导出，不新建包类型）。

## 6. 边界

- 恢复证据 = “release 含修复 + 观测机会下沉默”，不是运行时健康/部署系统证明；merged 终态不因 recovered 改变。
- 不可信/延迟/重复观测不能驱动抑制或恢复（沿用 ADR-023 信任语义）。
- schema v16：重建 `signal_observations` 放宽 disposition CHECK（新增 `pre_deploy`），其余复用 events + 既有 observations。
- 不提交/推送/部署未经授权。

## 7. 测试清单（TDD）

1. shanhaijing：矩阵三行为（NotIncluded 不回弹 + pre_deploy + event；Included 回弹 + 新文案；不可信来源 NotIncluded 仍回弹）；`Display`。
2. release_link：compare 状态映射（可注入 base URL 的本地测试服务器）、畸形输入 → Unknown、本地 git 祖先判定。
3. reconcile：deployed→observing→recovered 演进、not_deployed 事件、窗口/机会门槛、幂等去重、无活动不判定。
4. ingest CLI：受信来源 + merged + NotIncluded 不回弹；无 token → Unknown 回弹。
5. API：三态派生与无事件 unknown；UI 状态与事件标签；CLI 导出一致。
6. 门禁：clippy、check-arch（新模块）、traceability（ADR-030/REQ-011/DES-030）、web 全套、faux 冒烟。

## 8. 文档同步

- `docs/04` ADR-030；`docs/06` REQ-011；`docs/10` 矩阵行；`docs/03` 护栏第 13 条；`docs/07` §D 快照。
