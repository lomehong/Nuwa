# 发布关联与恢复证据 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans. Steps use `- [ ]`.

**Goal:** merged 复发按 release×commit 祖先关系分类（不再误回弹未部署噪声），serve 周期对账产出部署/恢复事件证据并派生真实状态。

**Architecture:** Store 只做矩阵决策（relation 由调用方算好传入）；`release_link` 模块做 GitHub compare/本地 git 判定与周期对账；serve 对账器与 ci reconcile 同 tick；API 从事件派生状态。

**Tech Stack:** Rust（shanhaijing/nuwa）、axum（serve + 测试假 GitHub）、React/Vitest。

**Spec:** `docs/superpowers/specs/2026-12-06-release-recovery-evidence-design.md`

## Global Constraints

- vendored 不碰；自建 crate `clippy --no-deps -D warnings` 零警告；行为改动带测试。
- 不可信来源/延迟/重复观测**永不**驱动抑制或恢复（ADR-023）。
- 事件 detail 必须有界、可解析（`fix_not_deployed env=… release=… fix=…` / `fix_deployed …` / `recovered window=… envs=… fix=… sha256=…`）。
- HTTP ingest 不做网络判定；仅 CLI `--trust-observations` 同步判定。
- 不提交/推送；构建前 `tasklist | grep nuwa`；产物用 shared-target；测试服务器用 127.0.0.1:0 + 注入 base URL（仿 `ci.rs` tests）。
- 窗口 `NUWA_RECOVERY_WINDOW_DAYS` 默认 7，范围 1–90。

---

### Task 1: shanhaijing 处置矩阵 + ReportOutcome::PreDeploy

**Files:** `crates/shanhaijing/src/lib.rs`（enum/relation/attested 入口/矩阵）、`crates/nuwa/src/main.rs`（`report_one_with_source` 新 match arm）

**Interfaces:**
- Produces: `shanhaijing::ReleaseRelation {Included, NotIncluded, Unknown}`；`Store::report_signal_attested(&Signal, now:i64, trusted_source:Option<&str>, relation:ReleaseRelation) -> ShanResult<ReportOutcome>`；`ReportOutcome::PreDeploy{fingerprint, occurrences}`。

- [ ] **Step 1: 失败测试**（lib.rs tests；复用 tests 里 issue→signal 辅助，先里把 issue set_state 到 Merged）

```rust
#[test]
fn pre_deploy_recurrence_stays_merged_and_records_deployment_event() {
    // 建 merged issue（report + set_state Merged with state_changed_at=10）
    // 可信时间≥state_changed_at 的信号，release_sha=Some("a"*40)
    let outcome = store.report_signal_attested(&signal, 20, Some("owner-import"), ReleaseRelation::NotIncluded).unwrap();
    assert!(matches!(outcome, ReportOutcome::PreDeploy { .. }));
    assert_eq!(store.get(&fp).unwrap().unwrap().state, "merged");
    // 事件存在且 detail 以 "fix_not_deployed " 开头
}
#[test]
fn deployed_recurrence_reopens_with_fix_ineffective_event() { /* Included → state new，最后一条 state_changed detail 含 "fix deployed" */ }
#[test]
fn untrusted_not_included_still_reopens() { /* source None → Regression + state new */ }
```

- [ ] **Step 2: 实现**
  1. `#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)] pub enum ReleaseRelation { Included, NotIncluded, #[default] Unknown }`。
  2. `ReportOutcome::PreDeploy { fingerprint: String, occurrences: u64 }` + Display impl（若 ReportOutcome 已有 Display 于 nuwa main 的 match，则补 arm：`pre_deploy : {fingerprint} — counted, release precedes fix (stays merged)`）。
  3. `report_signal_with_source` 改为委托 `report_signal_attested(..., ReleaseRelation::Unknown)`；矩阵分支插在现有 `matches!(state, State::Merged | State::Rejected)` 回弹分支**之前**：

```rust
} else if state == State::Merged
    && relation == ReleaseRelation::NotIncluded
    && observation.trusted_source.is_some()
{
    tx.execute("UPDATE issues SET occurrences=occurrences, severity=?2, log_sample=COALESCE(?3, log_sample) WHERE fingerprint=?1", ...)?; // 计数已在前面 UPDATE，可省
    record_event_on(&tx, &fp, now_ms, Some(&signal.repo), "system", "deployment",
        &format!("fix_not_deployed env={} release={} fix={}", env.unwrap_or("unknown"), release, commit))?;
    observation.disposition = "pre_deploy".into();
    ReportOutcome::PreDeploy { fingerprint: fp, occurrences }
} else if matches!(state, State::Merged | State::Rejected) { /* 既有回弹；Included 时 detail 换文案 */ }
```

  `commit` 来自 issues 行（查询增加 commit_sha 列）；`env/release` 来自 signal；Included+可信时回弹事件的 detail 用 `"regression: fix deployed, issue reported again"`。
- [ ] **Step 4: 测试** `cargo test -p shanhaijing` 全绿；`cargo check -p nuwa` 通过。

---

### Task 2: `release_link` 模块 — compare/本地 git/缓存

**Files:** Create `crates/nuwa/src/release_link.rs`；`main.rs` `mod release_link;`；`scripts/check-arch.py` 增加：

```python
"release_link": {"api", "serve", "web", "deliver", "repair", "guard", "check", "pipeline", "session", "settings"},
```

**Interfaces:**
- Produces:
  - `pub async fn relation_via_api(slug:&str, fix_sha:&str, release_sha:&str, token:&str, base_url:&str) -> shanhaijing::ReleaseRelation`
  - `pub fn relation_with_checkout(repo:&Path, fix_sha:&str, release_sha:&str) -> Option<shanhaijing::ReleaseRelation>`（对象不可达返回 None）
  - `pub fn valid_hex40(s:&str)->bool`（测试可复用）

- [ ] **Step 1: 失败测试**（本文件 tests：`TcpListener::bind("127.0.0.1:0")` + axum 返回 `{"status":"behind"}` 等，仿 `ci.rs` tests）

```rust
#[tokio::test]
async fn compare_status_maps_to_relation() {
    for (status, expected) in [("behind", Included), ("identical", Included), ("ahead", NotIncluded), ("diverged", NotIncluded)] {
        // serve /repos/acme/app/compare/{release}...{fix} → {"status": status}
        let got = relation_via_api("acme/app", &"f".repeat(40), &"a".repeat(40), "token", &base).await;
        assert_eq!(got, expected);
    }
    // 500/畸形 JSON/超时 → Unknown；slug 含空格或 sha 非 40hex → Unknown（直接返回，不发请求）
}
#[test]
fn checkout_ancestry_uses_merge_base() { /* temp repo：a→b→c；fix=a, release=c → Included；fix=c, release=a → NotIncluded；未知对象 → None */ }
```

- [ ] **Step 2: 实现**：`github_http_client()`（`crate::ci::github_http_client` 若 private 则复制 12 行超时客户端）；请求 `{base_url}/repos/{slug}/compare/{release}...{fix}`，Bearer token、10s 连接/30s 响应；解析 `status` 字段；任何错误/非 2xx → `Unknown`。本地 git：`git_ops::git(repo, ["cat-file","-e",&format!("{sha}^{{commit}}")])` 双对象 OK 后 `git_ops::git_ok(repo, ["merge-base","--is-ancestor",fix,release], 5s)` → 0=Included、1=NotIncluded、其它 None。
- [ ] **Step 3: 测试** `cargo test -p nuwa --bin nuwa "release_link::"` 全绿；`python scripts/check-arch.py`（20 模块）。

---

### Task 3: 恢复对账 `release_link::reconcile` + store 查询

**Files:** `crates/nuwa/src/release_link.rs`（reconcile + TTL 缓存）、`crates/shanhaijing/src/lib.rs`（两个查询）

**Interfaces:**
- Produces（store，带测试）：
  - `pub fn merged_operations(&self) -> ShanResult<Vec<(String fingerprint, String repo, String commit_sha, i64 state_changed_at)>>`
  - `pub fn trusted_release_activity(&self, repo:&str, since_ms:i64) -> ShanResult<Vec<(String fingerprint, Option<String> environment, Option<String> release_sha, i64 observed_at_ms)>>`（join issues 取 repo；`trusted_source IS NOT NULL AND time_status='trusted' AND observed_at_ms>=?`）
- Produces（nuwa）：
  - `pub async fn reconcile(store:&Arc<Store>, token:&str, now:i64, window_days:i64) -> anyhow::Result<Vec<String>>`
  - 决策纯函数 `pub(crate) fn recovery_verdict(commit:&str, merged_at:i64, now:i64, window_days:i64, per_env:&BTreeMap<String, EnvActivity>, relation: impl Fn(&str,&str)->ReleaseRelation) -> RecoveryVerdict`；`pub(crate) struct EnvActivity { fingerprint:String, release_sha:String, observed_at_ms:i64 }`

- [ ] **Step 1: 失败测试**（release_link tests，纯函数即可，不发网络）
  1. merged 8 天前、窗口 7、envA 最新观测 release 含 fix（Included）→ `Recovered{...}`；
  2. merged 1 天前 → `Observing`；
  3. envA included + envB latest not_included → `DeploymentNotReady`（事件 fix_not_deployed，含 envB）；
  4. 全 unknown → `Undecided`；
  5. 同输入第二次 reconcile → 不新增事件（按 detail 摘要去重；用 events_for 断言 counts 不变）。
- [ ] **Step 2: 实现**
  - reconcile：`merged_operations()` → 对每 issue 取 `trusted_release_activity(repo, now - window*86400_000)`，按 env（None→"unknown"）取最近一条；relation 先本地 git（runner `repo_path` 匹配 repo 的 rows：`store.list_runners()` 取 repo_path 存在者逐个试 `relation_with_checkout`，None 再 API）；进程内缓存 `Mutex<HashMap<(String,String,String),(ReleaseRelation,Instant)>>` TTL 3600s。
  - 事件写入：deployed→`fix_deployed`、not→`fix_not_deployed`、recovered→`recovered window=<w>d envs=<env:release@ms;…> fix=<commit> sha256=<digest>`（digest = sha256 of canonical detail sans digest）；写前 `store.events_for(fp, 200)` 检查最新同 kind 同 detail 前缀（recovered 比全等、deployment 比 env+release 片段）防重复；actor "system"，返回人类行。
- [ ] **Step 3: 测试** `cargo test -p shanhaijing merged_operations trusted_release_activity` + `cargo test -p nuwa --bin nuwa "release_link::tests::reconcil"` 全绿。

---

### Task 4: serve 接线 + 环境变量

**Files:** `crates/nuwa/src/serve.rs`

- [ ] **Step 1**：`startup_state` 读取 `NUWA_RECOVERY_WINDOW_DAYS`（`raw()` 解析 clamp 1..=90，默认 7；加入 `startup_config.values` 来源元数据，仿 `NUWA_SYNC_INTERVAL` 三行写法）。
- [ ] **Step 2**：`spawn_reconciler(store, token, period, window_days)`：在 `ci::reconcile_all` Ok 之后调用 `release_link::reconcile(&store, &token, now_ms(), window_days).await`；Err → `sync_error` webhook `format!("recovery reconcile failed: {error:#}")`。`serve()` 调用点传参。
- [ ] **Step 3**：serve test 断言 startup_config 新键默认 7 与非法值回落；`cargo test -p nuwa --bin nuwa "serve::" -- --test-threads=1`。

---

### Task 5: ingest CLI 同步关联

**Files:** `crates/nuwa/src/main.rs`（`run_ingest` + `report_one_with_source` 加 attested 包装）

**Interfaces:**
- Consumes: `release_link::{relation_via_api, valid_hex40}`、`Store::report_signal_attested`。
- Produces: `fn report_one_attested(store, signal, now, source:Option<&str>, relation) -> anyhow::Result<String>`（PreDeploy arm 文案 `pre_deploy : {fp} — counted, release precedes fix (stays merged)`）。

- [ ] **Step 1: 失败测试**（main tests，本地 fake GitHub 不可用时直接测"无 token/畸形 sha → Unknown 回弹"分支与 "NotIncluded 不回弹" 注入：抽 `relation_for_signal(store, signal, token:Option<&str>, base_url:&str) -> ReleaseRelation` 单测，覆盖 merged+commit+40hex+token 才调用 API 的门槛）。
- [ ] **Step 2: 实现**：`run_ingest` 循环内，`trusted_source.is_some()` 时先 `store.issue_terminal_commit(fp) -> Option<(String,Option<String>)>`（store 新查询，仅 state='merged' 返回 commit）→ 满足且 `valid_hex40(release)` → `relation_via_api(sl ug=signal.repo, fix, release, token=env_store::var("NUWA_GITHUB_TOKEN")?, base="https://api.github.com")`，短超时；否则 Unknown。调 `report_one_attested`。
- [ ] **Step 3**：`cargo test -p nuwa --bin nuwa ingest` 全绿。

---

### Task 6: API 派生 + UI + eventKinds + evidence CLI 导出

**Files:** `crates/nuwa/src/api/issues.rs`、`crates/nuwa/src/evidence.rs`、`web/src/features/issues/IssueObservations.tsx`、`web/src/lib/eventKinds.ts`、`web/src/test/msw.ts`

- [ ] **Step 1: 失败测试**
  - API：给 seed 的 detail issue 注入 `deployment` 事件（`record_event(kind "deployment", "fix_deployed env=prod release=… fix=…")`）→ `deployment_status=="deployed"`；`recovered` 事件 → `recovery_status=="recovered"`；无事件 → 两者 `unknown`（既有断言改新增）。
  - web：IssueObservations 显示 `deployment_status:"unknown"` 文案替换为映射（unknown→"未知"，deployed→"修复已部署"，not_deployed→"修复未部署"，recovered→"已恢复（证据）"；observing→"观察中"）。
- [ ] **Step 2: 实现**
  - `build_detail`：已构建 `timeline: Vec<TimelineItem>`；取其中 kind=`deployment` 的最新 detail：任一 `fix_not_deployed` → "not_deployed"，否则任一 `fix_deployed` → "deployed"，否则 "unknown"；kind=`recovery` 存在 → "recovered"，否则 deployed→"observing"，否则 "unknown"。
  - `evidence::cli --issue`：`--json`/`--output` 结构改为 `{"runs":[…原数组…],"deployment":[…events…],"recovery":[…events…]}`；文本模式追加两行状态；`--run` 不变。更新 CLI 测试。
  - `eventKinds`：`deployment: "部署证据" (info)`、`recovery: "恢复证据" (success)`。
- [ ] **Step 3**：`cargo test -p nuwa --bin nuwa "api::"` + `cd web && npm run typecheck && npx vitest run src/features/issues` 通过；ts 类型无需新增 DTO（状态字段已存在）。

---

### Task 7: 文档 + 追溯 + 最终门禁 + faux 冒烟

- [ ] **Step 1**：docs/04 ADR-030（决策 5 条：矩阵/阈值、HTTP 不判定、观察机会口径、事件即证据+幂等摘要、无 schema 变更）；docs/06 REQ-011；docs/10 行 `| REQ-011, NFR-003 | DES-030 / ADR-030 | … |`；docs/03 第 13 条；docs/07 §D 条目。
- [ ] **Step 2 门禁**：

```bash
cargo clippy --no-deps -p nuwa -p shanhaijing --all-targets -- -D warnings
cargo test -p shanhaijing && cargo test -p nuwa --bin nuwa "release_link::"
cargo test -p nuwa --bin nuwa ingest && cargo test -p nuwa --bin nuwa "api::"
cargo test -p nuwa --bin nuwa "serve::" -- --test-threads=1   # 若过慢改过滤 startup_config
python scripts/check-arch.py && python scripts/check-traceability.py
cd web && npm run typecheck && npm run lint && npm test && npm run build
```

- [ ] **Step 3**：faux 冒烟 `benchmark historical --case profile-unicode --output spike/agent-ssh-pipeline-20261206-09.json`（回归确认状态机改动未破坏交付路径），结果回填 docs/07。不提交。

---

## Self-Review 记录

- 覆盖：矩阵(T1)、判定(T2)、对账(T3/T4)、ingest(T5)、曝光(T6)、文档门禁(T7)。
- 口径一致：`PreDeploy`/detail 前缀/窗口 7d 在各任务一致；store 查询签名前后一致。
- 已知实现风险：issues 行需新增 commit_sha 读取（T1 查询列扩展）；`Store::get` 返回快照未必含 state（T5 用新查询而非快照）；events_for 顺序（最新在前，用于 dedupe）。
