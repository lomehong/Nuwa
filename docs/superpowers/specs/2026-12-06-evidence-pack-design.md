# 按问题单的可信验证材料（Evidence Pack）设计

- 日期：2026-12-06
- 状态：已批准（用户确认方案 A：类型化结果）
- 范围：`crates/nuwa`（evidence/verify/deliver/main/benchmark/api）、`crates/shanhaijing`（schema v15）、`web`、`scripts`（check-arch）、`docs/03|06|07|10`

## 1. 背景与目标

路线图第 ③ 项：按问题单构建可信验证材料。它要回答的问题：strict（`owner_trusted`）今天只覆盖仓库预写 oracle 的故障；未知故障走 `configured` / `failing_check` / `reproducer` legacy 模式，证据存在但（a）无结构化留存，（b）被门禁拒绝的运行**没有任何材料**——`trusted` 拒绝只留路径自由退出码，`legacy` 只把分支输出塞进错误文本。

目标：

1. 每次到达验证门的运行（交付成功或被拒绝）都产出一份结构化、机器可读、带完整性哈希的 `EvidencePack`，按问题单可聚合、可导出。
2. trust 只做**如实标注**（`owner_trusted` / `legacy_untrusted`、`owner_manifest` / `signal_only`），不新增信任层、不改变交付门槛语义。
3. 材料为第 ④ 项（发布关联与恢复证据）提供前置载体。

非目标：不把 legacy 模式升格为 strict；不引入依赖 pin 之外的运行时沙箱；不做模型能力评测（那是 benchmark 的职责）；不改红绿协议本身的判定条件。

## 2. 数据模型 `EvidencePack`

新模块 `crates/nuwa/src/evidence.rs`（登记进 `scripts/check-arch.py` 的 MODULE_RULES）。

```rust
pub struct EvidencePack {
    pub schema_version: u32,              // 1
    pub issue: IssueRef,                  // fingerprint/title/language/severity/occurrences
    pub repo: String,                     // nuwa.repo.json 的 repo slug（非本机路径）
    pub run_id: Option<String>,
    pub mode: String,                     // owner_trusted|configured|failing_check|reproducer
    pub trust: TrustSummary,              // level + owner_config_sha256 + manifest_sha256
                                          //   + oracle_base_exit + oracle_candidate_exit
    pub pins: Pins,                       // base_sha, candidate_tree, commit_sha,
                                          //   inputs_pin: owner_manifest|signal_only
    pub checks: Checks,                   // failing {command,target,timeout_secs,base,branch}
                                          //   + reproduce pair + deep checks
    pub diff: DiffRecord,                 // files/added/removed/touches_tests/touches_ci/forbidden_hits
    pub verdict: Verdict,                 // passed: bool + reason: Option<code>
    pub delivery: Option<DeliveryRecord>, // branch/commit/pr_url
    pub sha256: String,                   // 完整性哈希（见下）
    pub truncated: bool,                  // 任一输出被裁剪
}
```

- `CheckRecord` 复用 `CheckOutput` 语义：`ok` / `exit_code` / `timed_out` / `output`。输出在 `check_output` 已做 secrets 脱敏 + 4096 字符截断，pack 不重复放大。
- 拒绝原因码封闭集：`baseline_not_red`、`candidate_red`、`reproduce_not_reproduced`、`reproduce_still_fails`、`forbidden_paths`、`oracle_candidate_red`、`timed_out`、`invalid_check`。
- `inputs_pin`：owner_trusted/configured 有仓库侧判据来源 → `owner_manifest`；legacy 信号判据 → `signal_only`（如实标注无依赖 pin）。
- 完整性哈希：`sha256` 字段置空串，按结构体声明顺序 `serde_json::to_string` 得规范字节，sha256 后回填。测试锁定“同内容同哈希、改动输出即变哈希”。
- 整包 48KB 上限：超限时把 branch/reproduce/deep 输出替换为各自尾部 1KB 并置 `truncated=true`；不丢判定与哈希所需的骨架字段。

## 3. 采集与拒绝语义（verify.rs）

- `verify()` 内部在每步检查后立即记录到 pack；成功时把 pack 挂到 `VerificationEvidence.pack`。
- 门禁拒绝改为返回类型化错误：

```rust
pub struct VerificationRejected {
    pub pack: EvidencePack,
    pub reason: &'static str,   // 封闭原因码
    pub message: String,        // 与现有 bail 文案逐字一致（Display）
}
```

- 覆盖站点：trusted 路径 5 处（baseline exit、base check invalid、candidate exit、branch check、deep、forbidden）、legacy 路径 8 处（base 超时/无效、reproduce 未复现/仍红/超时、branch 仍红/超时、forbidden）。
- `owner oracle candidate: expected exit 0, got Some(1)` 等字符串**必须原样保留**：benchmark `historical`/`batch4` 与 CI 依赖这些字面量分类。
- 红绿判定条件本身不变（只有现有全部条件满足才 `Ok`）。

## 4. 持久化

### 4.1 schema v15（shanhaijing）

- `SCHEMA_VERSION = 15`；`migrate_v15`：`add_column_if_missing(conn, "runs", "evidence_json", "TEXT")`。
- `RunUpdate`、`RunRecord`、INSERT 与 `update_run` SQL 全链补字段；迁移幂等测试。

### 4.2 写入点

- 成功交付：`DeliverReport` 增 `evidence_json: String`（pack 脱敏后序列化、已裁剪）；写入 `sessions/<fp>/evidence.json`；run 行写 `verification_ok=true`、`verification_detail`、`evidence_json`。
- **补齐现有缺口**：今天 work 路径仅在 branch-only（无 PR）时写 verification 字段；PR 路径不写。本次统一为：分支-only、PR、独立 `fix` 三条路径都落 verification 字段 + `evidence_json`（保持既有原子事务边界，不加跨表事务）。
- 拒绝：`deliver` 在构造 `VerificationRejected` 时先写 session `evidence.json`；`work`/`fix` 调用方 downcast 该类型后写 `RunUpdate{ verification_ok: Some(false), evidence_json }`，**然后走原失败分类**（`delivery_requires_recovery`/`record_issue_failure` 的判定不变）。
- benchmark `historical`：拒绝分类依赖的字符串不变；session 目录会自然出现 `evidence.json`；`Trial` 增加 `evidence_sha256: Option<String>`（有 pack 时填）作为观测证据。

## 5. 曝光面

### 5.1 API（`crates/nuwa/src/api/issues.rs`）

- `GET /api/issues/{fp}/evidence`：该指纹所有 run 的证据摘要数组（run_id、started_at、mode、trust_level、passed、reason、sha256、inputs_pin）。证据字段缺失的历史 run 返回 `null` 摘要而不是报错。
- `GET /api/issues/{fp}/runs/{run_id}/evidence`：单个完整 pack（`application/json`，直接返回存储的 JSON）；run 不属于该指纹或不存在 → 404。
- 鉴权沿用现有读 API（UI token）。

### 5.2 控制台（`web/src/features/issues/`）

- 证据卡（绑定所选 run）扩展：trust 徽章（owner_trusted / legacy_untrusted）、判定（通过/拒绝 + 原因码中文化）、sha256 短显 + 复制、下载 `evidence.json`。
- 被拒运行显示同一卡片（今天仅错误文本）。
- 无 pack 的历史 run 保持原状（不编造）。

### 5.3 CLI

`nuwa evidence --db <path> (--issue <fp> | --run <id>) [--json] [--output <new JSON>]`

- `--issue`：汇总该指纹全部 run 的摘要；`--json` 输出数组；`--output` 写组合 JSON（`create_new`，拒绝覆盖）。
- `--run`：输出单个 pack。只读，不开 checkout、不写 store。

### 5.4 PR 正文

验证证据代码块后追加一行：`证据包: sha256:<前12位>（会话 evidence.json）`。正文其余结构与文案不变。

## 6. 边界与否定项

- pack 证明“这次验证实际看到了什么”，不证明模型能力、不等于完整回归。
- legacy 模式没有依赖/工具链 pin（`signal_only`）；owner_trusted 只 pin 了 owner 配置与 oracle 清单，也不是全环境 pin。
- 不做新的 `signal_pinned` 信任层（路线图问题的答案是“当前 strict 不覆盖未知故障”，材料让差异可见，是否升格另行决策）。
- 拒绝路径不改变失败计数、预算与恢复语义；只增加证据留存。
- 不提交/推送/部署由所有者单独授权。

## 7. 测试清单（TDD，先红后绿）

1. `evidence`：哈希稳定性与敏感性；48KB 裁剪与 `truncated`；脱敏在序列化前生效。
2. `verify`：trusted 候选红、legacy 分支仍红各返回 `VerificationRejected`，pack 含 base/branch 输出与原因码，且 `{:#}` 文案与旧值一致；成功路径 pack 与 `detail()` 语义一致。
3. `deliver`：成功落 run `evidence_json`（PR 与 branch-only 两形态）+ session 文件；拒绝路径错误仍可被现有分类识别。
4. `shanhaijing`：v15 迁移幂等；`RunUpdate`/`RunRecord` roundtrip。
5. API：两个端点 200/404、摘要 null 兼容。
6. CLI：参数互斥、`--output` create_new、摘要与单包输出。
7. web：证据卡渲染 trust/判定/哈希/下载；无 pack 降级。
8. 门禁：`clippy --no-deps -D warnings`、`check-arch.py`（新模块规则）、`check-traceability.py`、benchmark `historical` 分类回归（faux 冒烟）、web typecheck/lint/test/build。

## 8. 文档同步

- `docs/03-architecture.md`：验证证据一节补 EvidencePack 与拒绝材料。
- `docs/06-requirements.md`：新增一条需求（按问题单留存可信验证材料）并入追溯。
- `docs/07-open-items.md` §D：实现与验证快照、边界。
- `docs/10-traceability.md`：需求/设计编号同步，`check-traceability.py` 通过。
