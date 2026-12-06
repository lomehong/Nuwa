# Evidence Pack（按问题单可信验证材料）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 每次到达验证门的运行（成功或被拒绝）都产出结构化 `EvidencePack`：完整性哈希、按问题单可聚合导出（store/API/CLI/UI/PR），信任如实标注。

**Architecture:** `verify` 增量组包并以类型化错误 `VerificationRejected` 携带包；`deliver` 在身份可用处补全并加密（seal）、写 session 文件；`main` 把包写进 run 行；API/CLI/web 只读曝光。红绿判定与错误文案不变。

**Tech Stack:** Rust（nuwa/shanhaijing）、serde/serde_json、sha2、axum、ts-rs、React/Vitest。

**Spec:** `docs/superpowers/specs/2026-12-06-evidence-pack-design.md`

## Global Constraints

- vendored 纪律：`crates/rpi-*` 不动。
- 自建 crate `clippy --no-deps -p nuwa -p shanhaijing --all-targets -- -D warnings` 零警告；行为改动带测试。
- 凭证红线：包内一切文本必须已 `secrets.redact`；哈希在脱敏之后计算。
- 错误文案兼容：`owner oracle candidate: expected exit 0, got Some(1)`、`owner oracle baseline: expected exit 1, got Some(0/2)`、`failing_check does not pass on the branch`、`.nuwa/repro.sh still fails on the branch` 等字面量必须逐字保留（benchmark `historical`/`batch4` 依赖）。
- 本机坑：构建/验证前 `taskkill //F //IM nuwa.exe`；产物在 `C:/Users/lome/.cargo/shared-target/debug/nuwa.exe`；输出文件用 `create_new`，重跑换新路径。
- **不提交、不推送**：本计划所有任务省略 commit 步骤，除非用户明确授权。
- spec 小偏差（已定）：`EvidencePack.delivery` 只含 `branch/commit`，`pr_url` 以 run 行为准（密封早于 PR 创建，不在包内回填）。

---

### Task 1: shanhaijing schema v15 — `runs.evidence_json`

**Files:**
- Modify: `crates/shanhaijing/src/migration.rs`（SCHEMA_VERSION、迁移块、`migrate_v15`、迁移测试）
- Modify: `crates/shanhaijing/src/lib.rs`（`RunUpdate`、`RunRow`、`RUN_COLUMNS`、`run_from_row`、`update_run`）

**Interfaces:**
- Produces: `shanhaijing::RunUpdate { evidence_json: Option<String>, .. }`；`RunRow.evidence_json: Option<String>`。后续任务用它落包。

- [ ] **Step 1: 写失败测试**（`crates/shanhaijing/src/migration.rs` tests 模块内，跟现有迁移测试同风格）

```rust
#[test]
fn v15_adds_evidence_json_column_and_roundtrips() {
    let store = crate::Store::open(":memory:").expect("store");
    // 迁移测试风格参考本文件已有用例：构造 v14 库再 open。
    let record = store
        .start_run(&crate::RunStart {
            id: "run-ev".into(),
            fingerprint: "fp".into(),
            runner_id: "r".into(),
            repo: "acme/app".into(),
            started_at: 1,
            provider: None,
            model: None,
        })
        .expect("start");
    let _ = record;
    store
        .update_run("run-ev", &crate::RunUpdate {
            evidence_json: Some("{\"schema_version\":1}".into()),
            ..Default::default()
        })
        .expect("update");
    let got = store.run_by_id("run-ev").expect("q").expect("row");
    assert_eq!(got.evidence_json.as_deref(), Some("{\"schema_version\":1}"));
}
```

同时扩展/新增 v14→v15 升级测试（照抄文件里现有 “vN 旧库升级” 测试模式）。

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p shanhaijing v15_adds_evidence_json_column_and_roundtrips`
Expected: 编译失败（`evidence_json` 字段不存在）。

- [ ] **Step 3: 实现**

`migration.rs`：
1. `pub const SCHEMA_VERSION: i64 = 15;`
2. 在主迁移循环 v14 块之后追加：

```rust
if version < 15 {
    let tx = conn.transaction()?;
    migrate_v15(&tx)?;
    tx.pragma_update(None, "user_version", 15)?;
    tx.commit()?;
}
```

3. 新增：

```rust
/// v15: 按问题单的可信验证材料（redacted, sealed EvidencePack JSON）。
fn migrate_v15(conn: &Connection) -> ShanResult<()> {
    add_column_if_missing(conn, "runs", "evidence_json", "TEXT")
}
```

`lib.rs`：
1. `RunUpdate` 增加 `pub evidence_json: Option<String>,`（放 `error` 之后）。
2. `RunRow` 增加 `pub evidence_json: Option<String>,`。
3. `RUN_COLUMNS` 末尾追加 `, evidence_json`；`run_from_row` 追加 `evidence_json: row.get(28)?,`。
4. `update_run` 的 SQL 末尾追加 `evidence_json = COALESCE(?N, evidence_json)`（N = 现有最大编号 +1），params 末尾追加 `u.evidence_json`。

- [ ] **Step 4: 测试通过 + 全量 shanhaijing**

Run: `cargo test -p shanhaijing` — 全绿（含迁移幂等/旧库升级）。

---

### Task 2: `evidence` 模块 — EvidencePack 类型 / seal / fit

**Files:**
- Create: `crates/nuwa/src/evidence.rs`
- Modify: `crates/nuwa/src/main.rs`（`mod evidence;`，按字母序插在 `mod env_store;` 后）
- Modify: `scripts/check-arch.py`（MODULE_RULES）

**Interfaces:**
- Produces（后续任务消费）:
  - `evidence::EvidencePack`、`IssueRef`、`TrustSummary`、`Pins`、`CheckSnapshot`、`CheckRecord`、`DeepRecord`、`Checks`、`DiffRecord`、`Verdict`、`DeliveryRecord`
  - `EvidencePack::new(issue: &evidence::IssueRef, repo: &str, run_id: Option<&str>, mode: &str, trust: TrustSummary, pins: Pins) -> EvidencePack`（内部 `sha256` 为空串）
  - `EvidencePack::with_identity(self, repo: &str, run_id: Option<&str>) -> Self`（补身份、清哈希）
  - `EvidencePack::seal(self) -> Self`（先 fit 到 48KB，再对 sha256 置空的规范字节做 sha256 回填）
  - `EvidencePack::to_json(&self) -> String`
  - `impl From<&crate::issue::Issue> for IssueRef`

- [ ] **Step 1: 写失败测试**（`evidence.rs` 底部 `#[cfg(test)] mod tests`）

```rust
#[test]
fn seal_is_stable_and_output_sensitive() {
    let pack = sample_pack("branch green output");
    let a = pack.clone().seal();
    let b = pack.seal();
    assert_eq!(a.sha256, b.sha256);
    assert_eq!(a.sha256.len(), 64);
    let mut other = sample_pack("branch RED output");
    other.checks.failing.as_mut().unwrap().branch.as_mut().unwrap().ok = false;
    assert_ne!(a.sha256, other.seal().sha256);
}

#[test]
fn fit_truncates_outputs_but_keeps_structure_and_verdict() {
    let mut pack = sample_pack(&"x".repeat(40_000));
    pack.checks.reproduce = Some(CheckRecord {
        command: "npm test".into(),
        target: None,
        timeout_secs: 30,
        base: CheckSnapshot { ok: false, exit_code: Some(1), timed_out: false, output: "y".repeat(40_000) },
        branch: Some(CheckSnapshot { ok: true, exit_code: Some(0), timed_out: false, output: "z".repeat(40_000) }),
    });
    let sealed = pack.seal();
    assert!(sealed.truncated);
    assert!(sealed.to_json().len() <= PACK_MAX_BYTES);
    assert!(sealed.checks.failing.is_some());
    assert!(!sealed.verdict.passed);
    assert_eq!(sealed.sha256.len(), 64);
}
```

（`sample_pack(output: &str)` 辅助函数构造一个 passed=true 的完整包：failing check base red/branch green，trust owner_trusted，pins 固定值。）

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p nuwa --bin nuwa evidence::`（模块不存在 → 编译失败）

- [ ] **Step 3: 实现 `crates/nuwa/src/evidence.rs`**

```rust
//! 按问题单的可信验证材料（EvidencePack）。
//!
//! 纯数据类型 + 规范化序列化 + 完整性哈希 + 48KB 裁剪；不读环境、不做 IO。
//! 所有文本由调用方在记录前脱敏；本模块不接触 secrets。

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;
pub const PACK_MAX_BYTES: usize = 48 * 1024;
const TAIL_CHARS: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRef {
    pub fingerprint: String,
    pub title: String,
    pub language: String,
    pub severity: String,
    pub occurrences: u64,
}

impl From<&crate::issue::Issue> for IssueRef {
    fn from(issue: &crate::issue::Issue) -> Self {
        Self {
            fingerprint: issue.fingerprint.clone(),
            title: issue.title.clone(),
            language: issue.language.clone(),
            severity: issue.severity.clone(),
            occurrences: issue.occurrences,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustSummary {
    /// owner_trusted | legacy_untrusted
    pub level: String,
    pub owner_config_sha256: Option<String>,
    pub manifest_sha256: Option<String>,
    pub oracle_base_exit: Option<i32>,
    pub oracle_candidate_exit: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pins {
    pub base_sha: String,
    pub candidate_tree: String,
    pub commit_sha: Option<String>,
    /// owner_manifest | signal_only
    pub inputs_pin: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckSnapshot {
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRecord {
    pub command: String,
    pub target: Option<String>,
    pub timeout_secs: u64,
    pub base: CheckSnapshot,
    pub branch: Option<CheckSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeepRecord {
    pub command: String,
    pub base: CheckSnapshot,
    pub branch: Option<CheckSnapshot>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checks {
    pub failing: Option<CheckRecord>,
    pub reproduce: Option<CheckRecord>,
    pub deep: Vec<DeepRecord>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRecord {
    pub files: u64,
    pub added: u64,
    pub removed: u64,
    pub touches_tests: bool,
    pub touches_ci: bool,
    pub forbidden_hits: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub passed: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub branch: String,
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidencePack {
    pub schema_version: u32,
    pub issue: IssueRef,
    pub repo: String,
    pub run_id: Option<String>,
    pub mode: String,
    pub trust: TrustSummary,
    pub pins: Pins,
    pub checks: Checks,
    pub diff: DiffRecord,
    pub verdict: Verdict,
    pub delivery: Option<DeliveryRecord>,
    /// 完整性哈希：对 sha256 置空后的规范字节计算（字段声明序序列化）。
    pub sha256: String,
    pub truncated: bool,
}

impl EvidencePack {
    pub fn new(
        issue: IssueRef,
        repo: &str,
        run_id: Option<&str>,
        mode: &str,
        trust: TrustSummary,
        pins: Pins,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            issue,
            repo: repo.to_string(),
            run_id: run_id.map(str::to_string),
            mode: mode.to_string(),
            trust,
            pins,
            checks: Checks::default(),
            diff: DiffRecord::default(),
            verdict: Verdict::default(),
            delivery: None,
            sha256: String::new(),
            truncated: false,
        }
    }

    pub fn with_identity(mut self, repo: &str, run_id: Option<&str>) -> Self {
        self.repo = repo.to_string();
        self.run_id = run_id.map(str::to_string);
        self.sha256.clear();
        self
    }

    /// 先裁剪到整包上限，再计算并回填完整性哈希。
    pub fn seal(mut self) -> Self {
        self = self.fit();
        self.sha256.clear();
        let bytes = serde_json::to_vec(&self).expect("evidence pack serializes");
        self.sha256 = sha256_hex(&bytes);
        self
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("evidence pack serializes")
    }

    fn fit(mut self) -> Self {
        fn tail(text: &str) -> String {
            let skip = text.chars().count().saturating_sub(TAIL_CHARS);
            text.chars().skip(skip).collect()
        }
        let over = |pack: &EvidencePack| {
            serde_json::to_vec(pack).map(|b| b.len()).unwrap_or(0) > PACK_MAX_BYTES
        };
        if !over(&self) {
            return self;
        }
        self.truncated = true;
        for (base, branch) in self.all_output_slots() {
            *base = tail(base);
            if let Some(branch) = branch {
                *branch = tail(branch);
            }
        }
        if over(&self) {
            for (base, branch) in self.all_output_slots() {
                base.clear();
                if let Some(branch) = branch {
                    branch.clear();
                }
            }
        }
        self
    }

    fn all_output_slots(&mut self) -> Vec<(&mut String, Option<&mut String>)> {
        let mut slots: Vec<(&mut String, Option<&mut String>)> = Vec::new();
        if let Some(check) = &mut self.checks.failing {
            let branch = check.branch.as_mut().map(|b| &mut b.output);
            slots.push((&mut check.base.output, branch));
        }
        if let Some(check) = &mut self.checks.reproduce {
            let branch = check.branch.as_mut().map(|b| &mut b.output);
            slots.push((&mut check.base.output, branch));
        }
        for deep in &mut self.checks.deep {
            let branch = deep.branch.as_mut().map(|b| &mut b.output);
            slots.push((&mut deep.base.output, branch));
        }
        slots
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
```

`main.rs` 加 `mod evidence;`。

`scripts/check-arch.py` MODULE_RULES 增加一行（模块间黑名单，evidence 只允许依赖 issue）：

```python
"evidence": {
    "api", "serve", "deliver", "repair", "verify", "guard", "check", "web",
    "session", "settings", "git_ops", "instructions", "trace", "recovery", "secrets",
},
```

- [ ] **Step 4: 测试通过**

Run: `cargo test -p nuwa --bin nuwa evidence::` → 全绿。
Run: `python scripts/check-arch.py` → 通过（新模块登记）。

---

### Task 3: verify trusted 路径 — 增量组包 + `VerificationRejected`

**Files:**
- Modify: `crates/nuwa/src/verify.rs`（新增错误类型与 helper、`VerificationEvidence.pack`）
- Modify: `crates/nuwa/src/verify/trusted.rs`（`verify_candidate` 组包，`require_*` 失败带包）

**Interfaces:**
- Produces:
  - `verify::VerificationRejected { pack: evidence::EvidencePack, reason: &'static str, message: String }`（`Display` = `message`，`std::error::Error`）
  - `verify::VerificationEvidence { /* 原字段 */, pub pack: evidence::EvidencePack }`
  - `verify::snapshot(&CheckOutput) -> evidence::CheckSnapshot`（`pub(crate)`）

- [ ] **Step 1: 写失败测试**（`verify.rs` tests 模块，先读该模块现有 trusted 拒绝测试的搭建方式并复用其 fixture）

```rust
#[tokio::test]
async fn trusted_candidate_red_rejection_carries_sealed_pack() {
    // 复用现有 “strict 拒绝候选红” 测试的仓库/配置搭建（oracle 脚本让候选红）。
    let error = run_trusted_rejection_fixture().await;
    let rejected = error
        .downcast_ref::<VerificationRejected>()
        .expect("typed rejection");
    assert_eq!(rejected.reason, "oracle_candidate_red");
    assert!(!rejected.pack.verdict.passed);
    assert_eq!(rejected.pack.verdict.reason.as_deref(), Some("oracle_candidate_red"));
    assert_eq!(rejected.pack.sha256.len(), 64);
    assert!(format!("{error:#}").contains("owner oracle candidate: expected exit 0"));
}
```

（`run_trusted_rejection_fixture` 在测试模块内部实现：参照现有 `strict` 测试构造 owner oracle 基线红/候选红的临时仓；**不得**改成新语义。）

- [ ] **Step 2: 运行确认失败**：`cargo test -p nuwa --bin nuwa trusted_candidate_red_rejection_carries_sealed_pack` → 编译失败（类型不存在）。

- [ ] **Step 3: 实现**

`verify.rs` 顶部新增：

```rust
/// 门禁拒绝携带的验证材料：证据与检查同源，拒绝也有结构化留痕。
#[derive(Debug)]
pub struct VerificationRejected {
    pub pack: crate::evidence::EvidencePack,
    pub reason: &'static str,
    pub message: String,
}

impl std::fmt::Display for VerificationRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for VerificationRejected {}

pub(crate) fn reject(
    pack: crate::evidence::EvidencePack,
    reason: &'static str,
    message: String,
) -> anyhow::Error {
    anyhow::Error::new(VerificationRejected { pack: pack.seal(), reason, message })
}

pub(crate) fn snapshot(out: &CheckOutput) -> crate::evidence::CheckSnapshot {
    crate::evidence::CheckSnapshot {
        ok: out.ok,
        exit_code: out.exit_code,
        timed_out: out.timed_out,
        output: out.output.clone(),
    }
}
```

`VerificationEvidence` 增加 `pub pack: crate::evidence::EvidencePack,`（两个构造点：`verify_candidate`（trusted）与 `verify_legacy` 都会产生，由 Task 4 完成后者）。

`trusted.rs::verify_candidate` 重写为（保留全部现有校验与文案；`pack` 在每步前更新，失败时 `reject`）：

```rust
pub(super) async fn verify_candidate(...) -> anyhow::Result<VerificationEvidence> {
    let oracle = self.oracle.as_ref().context("missing frozen owner oracle")?;
    let _execution = oracle.execution.lock().await;
    self.assert_integrity(repo)?;
    self.assert_base_inputs(repo, base)?;
    self.assert_base_inputs(repo, tree)?;

    let provenance = self.provenance(base, tree);
    let mut pack = crate::evidence::EvidencePack::new(
        crate::evidence::IssueRef::from(issue),
        "",
        None,
        "owner_trusted",
        crate::evidence::TrustSummary {
            level: "owner_trusted".into(),
            owner_config_sha256: provenance.owner_config_sha256.clone(),
            manifest_sha256: provenance.manifest_sha256.clone(),
            oracle_base_exit: None,
            oracle_candidate_exit: None,
        },
        crate::evidence::Pins {
            base_sha: base.to_string(),
            candidate_tree: tree.to_string(),
            commit_sha: None,
            inputs_pin: "owner_manifest".into(),
        },
    );

    let base_out = oracle.run_tree(repo, base, secrets).await?;
    pack.trust.oracle_base_exit = base_out.exit_code;
    if let Err(error) = require_exit(&base_out, 1, "owner oracle baseline") {
        let reason = if base_out.timed_out { "timed_out" } else if base_out.exit_code == Some(0) { "baseline_not_red" } else { "invalid_check" };
        return Err(super::reject(pack, reason, format!("{error:#}")));
    }
    let target = oracle.private.path().join("target");
    let env = &oracle.env;
    let failing_base = private_check(&target, &issue.failing_check, env, secrets).await?;
    if let Err(error) = require_valid_check(&failing_base, "base failing_check") {
        let reason = if failing_base.timed_out { "timed_out" } else { "invalid_check" };
        pack.checks.failing = Some(crate::evidence::CheckRecord {
            command: issue.failing_check.command.clone(),
            target: issue.failing_check.target.clone(),
            timeout_secs: issue.failing_check.timeout_secs,
            base: super::snapshot(&failing_base),
            branch: Some(super::snapshot(&failing_branch_placeholder_unused())),
        });
        return Err(super::reject(pack, reason, format!("{error:#}")));
    }
    // ↑ 上面这个占位写法不可留；正确做法：先建 record 只填 base，branch 稍后补：
    //   let mut failing = CheckRecord { command, target, timeout_secs, base: snapshot(&failing_base), branch: None };
    //   ...失败分支 pack.checks.failing = Some(failing) 后再 reject。
    ...
}
```

**实现时以“少量 helper + 明确步骤”落地**（占位行不得进入代码）：

1. `let mut failing = CheckRecord { command: .., target: .., timeout_secs: .., base: snapshot(&failing_base), branch: None };`
2. deep 基线循环：每个 base `require_valid_check` 失败 → 把已收集 deep 与当前 base 写入 `pack.checks.deep`，reason 同上。
3. `candidate_out`：`pack.trust.oracle_candidate_exit = candidate_out.exit_code;` 失败 → reason `oracle_candidate_red`，并在 `pack.checks` 里保留已记录的 failing base。
4. `failing_branch`：`failing.branch = Some(snapshot(&failing_branch)); pack.checks.failing = Some(failing);` 失败 → reason `candidate_red`。
5. deep branch 失败 → reason `candidate_red`。
6. diff 汇总后写入 `pack.diff`；`forbidden_hits` 非空 → reason `forbidden_paths`。
7. 全部通过：`pack.verdict = Verdict { passed: true, reason: None };`（不 seal，deliver 补身份后 seal）。

对应失败映射表（逐字保留 message）：

| 站点 | reason |
|---|---|
| owner oracle baseline 超时 | `timed_out` |
| owner oracle baseline exit=Some(0) | `baseline_not_red` |
| owner oracle baseline 其他 | `invalid_check` |
| base failing_check 无效/超时 | `timed_out` / `invalid_check` |
| base deep 无效 | `invalid_check` |
| owner oracle candidate ≠0 | `oracle_candidate_red` |
| candidate failing_check ≠0 | `candidate_red` |
| candidate deep ≠0 | `candidate_red` |
| forbidden paths | `forbidden_paths` |

- [ ] **Step 4: 测试通过 + 既有 trusted 测试不回归**

Run: `cargo test -p nuwa --bin nuwa verify::` → 全绿（含新测试；既有 strict 测试文案断言不变）。

---

### Task 4: verify legacy 路径 — 拒绝带包

**Files:**
- Modify: `crates/nuwa/src/verify.rs`（`verify_legacy` 组包；成功路径补 `evidence.pack`）

**Interfaces:**
- Consumes: Task 3 的 `reject/snapshot/VerificationRejected/VerificationEvidence.pack`
- Produces: `verify_legacy` 成功返回含 `pack`（mode 为 `configured|failing_check|reproducer`，`trust.level="legacy_untrusted"`，`inputs_pin="signal_only"`）。

- [ ] **Step 1: 写失败测试**

```rust
#[tokio::test]
async fn legacy_branch_still_red_rejection_carries_pack() {
    // 复用现有 legacy 分支红的 fixture：failing_check 在 base 红、候选不改或坏改。
    let error = run_legacy_branch_red_fixture().await;
    let rejected = error.downcast_ref::<VerificationRejected>().expect("typed");
    assert_eq!(rejected.reason, "candidate_red");
    assert!(format!("{error:#}").contains("failing_check does not pass on the branch"));
    assert!(rejected.pack.checks.failing.as_ref().unwrap().branch.as_ref().unwrap().output.len() > 0);
}

#[tokio::test]
async fn legacy_success_pack_matches_detail() {
    // 复用现有 legacy 成功 fixture。
    let (evidence, _issue) = run_legacy_success_fixture().await;
    assert_eq!(evidence.pack.mode, evidence.mode);
    assert!(evidence.pack.verdict.passed);
    assert_eq!(evidence.pack.trust.level, "legacy_untrusted");
    assert_eq!(evidence.pack.pins.inputs_pin, "signal_only");
    assert!(evidence.pack.sha256.is_empty(), "seal 由 deliver 负责");
}
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现 `verify_legacy`**

1. 入口建包（`mode` 暂空，`checks` 逐步填）：

```rust
let mut pack = crate::evidence::EvidencePack::new(
    crate::evidence::IssueRef::from(issue),
    "",
    None,
    "", // 模式在判定后回填
    crate::evidence::TrustSummary { level: "legacy_untrusted".into(), ..Default::default() },
    crate::evidence::Pins {
        base_sha: base.to_string(),
        candidate_tree: String::new(), // verify() 外层已有 tree，组包时传入或最后回填
        commit_sha: None,
        inputs_pin: "signal_only".into(),
    },
);
```

> 注意：`verify_legacy` 当前签名不含 `tree`。最小改动：`verify()` 在调用后回填 `evidence.pack.pins.candidate_tree = tree.clone();` 与 `pack.pins.base_sha`（`base` 参数已是 resolved sha）。

2. 每个失败站点改为：

```rust
if failing_base.timed_out {
    pack.checks.failing = Some(CheckRecord { command: issue.failing_check.command.clone(), target: issue.failing_check.target.clone(), timeout_secs: issue.failing_check.timeout_secs, base: snapshot(&failing_base), branch: None });
    return Err(reject(pack, "timed_out", format!("failing_check timed out on base after {}s:\n{}", issue.failing_check.timeout_secs, failing_base.output)));
}
```

3. 分支结果到达后回填 `branch`；`configured`/`reproducer` 模式的 base/branch 写入 `pack.checks.reproduce`。
4. diff 写入 `pack.diff`；`forbidden_hits` → `forbidden_paths`。
5. 成功：`pack.mode = mode.into(); pack.verdict = Verdict{passed:true,..};` 返回 `VerificationEvidence { pack, .. }`。

逐字保留的 message 对照（reason）：

| 站点 | reason |
|---|---|
| base failing_check 超时/无效 | `timed_out` / `invalid_check` |
| reproduce 超时（base/branch） | `timed_out` |
| reproduce 在 base 绿（未复现） | `reproduce_not_reproduced` |
| reproduce 在 branch 仍红 | `reproduce_still_fails` |
| failing_check branch 超时 | `timed_out` |
| failing_check branch 仍红 | `candidate_red` |
| forbidden paths | `forbidden_paths` |

- [ ] **Step 4: 测试通过**

Run: `cargo test -p nuwa --bin nuwa verify::` → 全绿。

---

### Task 5: 全 workspace 编译修复（调用点 + benchmark）

**Files:**
- Modify: `crates/nuwa/src/deliver.rs`、`crates/nuwa/src/benchmark/historical.rs`、`crates/nuwa/src/verify.rs` tests、其它编译报错点

**Interfaces:**
- Consumes: `VerificationEvidence.pack`
- Produces: 编译通过；`benchmark historical` 的拒绝分类字面量仍工作（既有测试保护）。

- [ ] **Step 1: 编译定位**

Run: `cargo check -p nuwa --all-targets`；逐个修复构造 `VerificationEvidence` 的测试（补 `pack` 字段用 `EvidencePack::new(...)` 最小包）。

- [ ] **Step 2: benchmark 拒绝路径补钉**

`historical.rs::run_pipeline` 的拒绝分类分支（`Err(error) if … "owner oracle candidate: expected exit 0, got Some(1)"`）内加：

```rust
row.evidence_sha256 = error
    .downcast_ref::<crate::verify::VerificationRejected>()
    .map(|rejected| rejected.pack.sha256.clone());
```

`Trial` 增加字段：

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub evidence_sha256: Option<String>,
```

`Trial::new` 置 `None`；成功分支从 `report` 取（Task 6 给 `DeliverReport.evidence_sha256` 后接线，本任务先留 `None` 接线点）。

- [ ] **Step 3: 测试**

Run: `cargo test -p nuwa --bin nuwa benchmark::historical` → 全绿；`cargo check -p nuwa --all-targets` 通过。

---

### Task 6: deliver — seal、session `evidence.json`、PR 摘要行

**Files:**
- Modify: `crates/nuwa/src/deliver.rs`

**Interfaces:**
- Consumes: `verify()` 返回的 `evidence.pack`、`VerificationRejected`
- Produces:
  - `DeliverReport { .., pub evidence_json: String, pub evidence_sha256: String }`
  - 成功/拒绝都写 `sessions/<short_fp>/evidence.json`（sealed、已脱敏 JSON）

- [ ] **Step 1: 写失败测试**（`deliver.rs` tests，复用其 fake API fixture）

```rust
#[tokio::test]
async fn rejection_writes_session_evidence_and_keeps_message() {
    // 复用现有 “candidate red” fake-fixture（FailPoint/脚本化 API 模式）。
    let outcome = run_candidate_red_delivery().await;
    let error = outcome.expect_err("candidate red must reject");
    assert!(format!("{error:#}").contains("owner oracle candidate: expected exit 0"));
    let evidence = outcome_dir().join(format!("{}/evidence.json", short_fp()));
    let raw = std::fs::read_to_string(evidence).expect("evidence.json exists on rejection");
    let value: serde_json::Value = serde_json::from_str(&raw).expect("valid json");
    assert_eq!(value["verdict"]["passed"], false);
    assert_eq!(value["sha256"].as_str().unwrap().len(), 64);
}

#[tokio::test]
async fn success_report_carries_sealed_evidence_json() { /* 同 fixture 成功路径 */ }
```

（`run_candidate_red_delivery` 复用文件内既有 `ApiMode`/`FailPoint` fixture；检查现有测试如何拼 `sessions_dir`。）

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

1. `DeliverReport` 增加 `pub evidence_json: String, pub evidence_sha256: String`。
2. 验证门处：

```rust
let mut evidence = match ownership.wait(None, crate::verify::verify(...)).await {
    Ok(evidence) => evidence,
    Err(error) => {
        let error = match error.downcast::<crate::verify::VerificationRejected>() {
            Ok(rejected) => {
                let mut rejected = *rejected;
                rejected.pack = rejected.pack.with_identity(repo_id, run_id).seal();
                let path = sessions_dir.join(issue.short_fingerprint()).join("evidence.json");
                std::fs::create_dir_all(path.parent().context("evidence dir")?)?;
                std::fs::write(&path, rejected.pack.to_json()).context("write evidence pack")?;
                anyhow::Error::new(rejected)
            }
            Err(other) => other,
        };
        return Err(error);
    }
};
```

   （`ownership.wait` 若签名不匹配，用与现有代码一致的写法把 future 包起来；错误必须保持 `VerificationRejected` 类型穿透。）

3. 成功路径：commit 生成后（`let mut commit = git(...)` 之后、PR 创建前）：

```rust
let pack = evidence
    .pack
    .with_identity(repo_id, run_id)
    .with_delivery(branch.clone(), commit.clone()) // 新增 helper：self.delivery = Some(DeliveryRecord{..})
    .seal();
let evidence_sha256 = pack.sha256.clone();
let evidence_json = pack.to_json();
let path = sessions_dir.join(issue.short_fingerprint()).join("evidence.json");
std::fs::create_dir_all(path.parent().context("evidence dir")?)?;
std::fs::write(&path, &evidence_json).context("write evidence pack")?;
```

   若 `repository`/`run_id` 在该作用域命名不同（`repo_id`/`run_id` 已存在，见 `DeliveryRequest`），按实际名使用。

4. PR 正文：在 `## 验证证据` 代码块后加行：

```rust
format!("## 验证证据\n\n```text\n{evidence}```\n\n证据包: sha256:{}（会话 evidence.json）\n\n", &evidence_sha256[..12.min(evidence_sha256.len())])
```

5. `Ok(DeliverReport{ .., evidence_json, evidence_sha256, .. })`。

- [ ] **Step 4: 测试**

Run: `cargo test -p nuwa --bin nuwa deliver:: -- --test-threads=1`（本机 deliver 用例需串行，见 docs/07 已知边界）→ 全绿。

---

### Task 7: main 路径 — run 落 `evidence_json`（成功三路径 + 拒绝）

**Files:**
- Modify: `crates/nuwa/src/main.rs`（work 交付 Ok/Err、fix 交付 Ok/Err）

**Interfaces:**
- Consumes: `DeliverReport.evidence_json`、`verify::VerificationRejected`
- Produces: 所有到达验证门的 run 行都带 `verification_ok/detail/evidence_json`；PR 路径不再缺验证字段。

- [ ] **Step 1: 写失败测试**（`main.rs` tests，扩展已有 faux work 端到端用例）

```rust
// 现有 “verification evidence must land on the run” 断言之后补：
assert!(
    run.evidence_json.as_deref().map(|json| json.contains("\"schema_version\":1")).unwrap_or(false),
    "sealed evidence pack must land on the run"
);
```

再加一条拒绝用例（复用现有 negative-control faux 场景——无op 声称修复被门禁拒绝——若已有）：

```rust
assert_eq!(run.evidence_json.as_deref().map(|j| j.contains("\"passed\":false")), Some(true));
assert_eq!(run.verification_ok, Some(false));
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

work 路径，`pipeline::deliver` 成功 `Ok(d)` 之后（trace 之前）统一落库：

```rust
persist_run(
    store,
    &run_id,
    shanhaijing::RunUpdate {
        verification_ok: Some(true),
        verification_detail: Some(delivered.verification_detail.clone()),
        evidence_json: Some(delivered.evidence_json.clone()),
        ..Default::default()
    },
)
.await;
```

现有 branch-only 块里的重复 `verification_ok/verification_detail` 行删除（保留 branch/commit/session_dir）。

work 路径 `Err(e)` 分支、在既有 `TokenGateExceeded/PrQuotaExceeded` 判定**之前**：

```rust
if let Some(rejected) = e.downcast_ref::<crate::verify::VerificationRejected>() {
    persist_run(
        store,
        &run_id,
        shanhaijing::RunUpdate {
            verification_ok: Some(false),
            verification_detail: Some(bounded_text(&secrets.redact(&rejected.message))),
            evidence_json: Some(rejected.pack.to_json()),
            ..Default::default()
        },
    )
    .await;
}
```

fix 路径同样处理：`Err(error)` 分支在 `delivery_requires_recovery` 判定前落库；成功路径在 3737 附近既有 `update_run` 里追加 `evidence_json: Some(secrets.redact(&delivered.evidence_json))`。

注意：bounded_text 对 message 有长度截断；evidence_json 不再二次 redact（deliver 已脱敏后密封，redact 会破坏哈希）。

- [ ] **Step 4: 测试**

Run: `cargo test -p nuwa --bin nuwa work_ -- --test-threads=1`（按实际测试名过滤；faux e2e 较慢，属预期）→ 全绿。

---

### Task 8: benchmark historical 接线 + faux 冒烟

**Files:**
- Modify: `crates/nuwa/src/benchmark/historical.rs`
- Test: `spike/agent-ssh-pipeline-<新路径>.json`（冒烟证据）

- [ ] **Step 1: 实现接线**

成功分支 `row.evidence_sha256 = Some(report.evidence_sha256.clone());`（`DeliverReport` 新字段）；拒绝分支已在 Task 5 接好。

- [ ] **Step 2: 单测 + 冒烟**

Run: `cargo test -p nuwa --bin nuwa benchmark::historical` → 全绿。
Run（后台，Windows 已知慢）：

```bash
"C:/Users/lome/.cargo/shared-target/debug/nuwa.exe" benchmark historical \
  --source "F:/Development/Code/nodejs/agent-ssh" \
  --output "F:/Development/Code/Rust/Nuwa/spike/agent-ssh-pipeline-20261206-08.json" \
  --case profile-unicode
```

Expected：`pass`；known-patch 行 `evidence_sha256` 为 64 位；noop 行 `evidence_sha256` 有值且 `evidence` 目录含 `evidence.json`。

---

### Task 9: API — 摘要索引 + 完整包 + RunDto 摘要

**Files:**
- Modify: `crates/nuwa/src/api/issues.rs`（DTO + 两个 handler + `detail` 里解析摘要）
- Modify: `crates/nuwa/src/api/mod.rs`（两条路由）

**Interfaces:**
- Produces:
  - `GET /api/v1/issues/{fp}/evidence` → `Json<Vec<EvidenceIndexEntryDto>>`
  - `GET /api/v1/issues/{fp}/runs/{run_id}/evidence` → `Json<serde_json::Value>`（存储的完整包；缺失 404）
  - `RunDto.evidence: Option<EvidenceSummaryDto>`

- [ ] **Step 1: 写失败测试**（`issues.rs` tests，沿用现有 `serve`/router 测试 helper）

```rust
#[tokio::test]
async fn evidence_endpoints_return_summary_and_full_pack() {
    // 复用现有 API 测试 bootstrap：插入 issue + run（update_run 写 evidence_json 固定样例）。
    let index = get_json(&app, "/api/v1/issues/fp/evidence").await;
    assert_eq!(index[0]["evidence"]["trust_level"], "owner_trusted");
    let full = get_json(&app, "/api/v1/issues/fp/runs/run-1/evidence").await;
    assert_eq!(full["schema_version"], 1);
    // 历史 run 无包 → evidence: null
    // 不存在 run → 404
}
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

DTO：

```rust
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct EvidenceSummaryDto {
    pub run_id: String,
    #[serde(rename = "started_at_ms")]
    pub started_at: i64,
    pub mode: String,
    pub trust_level: String,
    pub passed: bool,
    pub reason: Option<String>,
    pub sha256: String,
    pub inputs_pin: String,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct EvidenceIndexEntryDto {
    pub run_id: String,
    #[serde(rename = "started_at_ms")]
    pub started_at: i64,
    pub evidence: Option<EvidenceSummaryDto>,
}
```

摘要解析 helper（容错，坏 JSON → None）：

```rust
fn evidence_summary(run: &shanhaijing::RunRow) -> Option<EvidenceSummaryDto> {
    let value: serde_json::Value = serde_json::from_str(run.evidence_json.as_deref()?).ok()?;
    Some(EvidenceSummaryDto {
        run_id: run.id.clone(),
        started_at: run.started_at,
        mode: value["mode"].as_str().unwrap_or_default().to_string(),
        trust_level: value["trust"]["level"].as_str().unwrap_or_default().to_string(),
        passed: value["verdict"]["passed"].as_bool().unwrap_or(false),
        reason: value["verdict"]["reason"].as_str().map(str::to_string),
        sha256: value["sha256"].as_str().unwrap_or_default().to_string(),
        inputs_pin: value["pins"]["inputs_pin"].as_str().unwrap_or_default().to_string(),
    })
}
```

handlers：签名与 `issues::detail` 相同的 extractor（State/Path/用户会话），实现：
- index：取该指纹 runs（用 `detail` 同款查询），映射 `EvidenceIndexEntryDto`。
- full：校验 run 属于该 fp 且有 evidence_json → `Json(Value)`；否则 `ApiError::NotFound`。

`RunDto` 增加 `pub evidence: Option<EvidenceSummaryDto>,`；`issues::detail` 组装 RunDto 时填 `evidence_summary(&run)`。

路由（api/mod.rs）：

```rust
.route("/issues/{fp}/evidence", get(issues::evidence_index))
.route("/issues/{fp}/runs/{run_id}/evidence", get(issues::evidence_detail))
```

- [ ] **Step 4: 测试 + 类型导出**

Run: `cargo test -p nuwa --bin nuwa api::` → 全绿。
Run: `cargo test -p nuwa --features ts-export export_bindings` → 通过；按仓库流程归一化 `web/src/lib/api-types/`（bigint→number、去尾随空白），新文件 `EvidenceSummaryDto.ts`/`EvidenceIndexEntryDto.ts` 生成，`RunDto.ts` 更新。

---

### Task 10: CLI `nuwa evidence`

**Files:**
- Modify: `crates/nuwa/src/main.rs`（usage + dispatch，参照 `recover` 的接法）
- Modify: `crates/nuwa/src/evidence.rs`（`pub fn cli(args: Vec<String>) -> anyhow::Result<()>`）

**Interfaces:**
- Produces: `nuwa evidence --db <path> (--issue <fp> | --run <id>) [--json] [--output <new JSON>]`

- [ ] **Step 1: 写失败测试**（`evidence.rs` tests，纯参数解析 + 输出路径校验的纯函数）

```rust
#[test]
fn cli_requires_one_selector_and_supports_json_and_output() {
    assert!(parse_cli(vec![]).is_err());
    let opts = parse_cli(vec!["--issue".into(), "fp".into(), "--json".into()]).expect("valid");
    assert_eq!(opts.target, CliTarget::Issue("fp".into()));
    assert!(opts.json);
    assert!(parse_cli(vec!["--issue".into(), "fp".into(), "--run".into(), "r".into()]).is_err());
}
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

`evidence::cli`：`parse_cli`（`--db` 默认 `shanhaijing.db`、`--issue|--run` 互斥、`--json`、`--output`）+ 执行：
- `--issue`：`Store::open` → 该指纹 runs → 摘要文本表（run_id/时间/trust/verdict/sha 前 12）或 `--json` 数组；`--output` 写组合包数组（**只含有效包**），`OpenOptions::create_new(true)`。
- `--run`：单包 JSON 输出或摘要；`--output` 写单包。
- `main.rs` usage 行与 `Some("evidence")` dispatch。

- [ ] **Step 4: 测试**

Run: `cargo test -p nuwa --bin nuwa evidence::cli` → 全绿；`nuwa evidence --help` 冒烟。

---

### Task 11: 控制台 — 证据包卡片

**Files:**
- Modify: `web/src/features/issue-detail/IssueEvidence.tsx`（`VerificationBlock` 扩展）
- Modify: `web/src/lib/api-types/RunDto.ts`（重新生成后已含 evidence）
- Modify: `web/src/test/msw.ts`（RunDto fixture 默认 `evidence: null`）
- Test: `web/src/features/issue-detail/IssueEvidence.test.tsx`（新建或扩展）

- [ ] **Step 1: 写失败测试**

```tsx
it("renders trust badge, verdict, digest and download for a packed run", async () => {
  const run = makeRun({ evidence: { run_id: "r1", started_at_ms: 1, mode: "owner_trusted", trust_level: "owner_trusted", passed: false, reason: "candidate_red", sha256: "a".repeat(64), inputs_pin: "owner_manifest" } });
  render(<IssueEvidence run={run} attempt={1} />);
  expect(screen.getByText("owner_trusted")).toBeInTheDocument();
  expect(screen.getByText("拒绝")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /下载证据包/ })).toBeInTheDocument();
  expect(screen.getByText(/aaaaaaaaaaaa/)).toBeInTheDocument();
});

it("keeps the legacy block when the run has no pack", () => {
  render(<IssueEvidence run={makeRun({ evidence: null })} attempt={1} />);
  expect(screen.queryByRole("button", { name: /下载证据包/ })).not.toBeInTheDocument();
});
```

- [ ] **Step 2: 运行确认失败**：`cd web && npm test -- IssueEvidence` → FAIL。

- [ ] **Step 3: 实现**

`VerificationBlock` 内、现有 “验证” 行下加（有 `run.evidence` 时渲染）：

```tsx
{run.evidence ? (
  <div className="mt-2 flex flex-wrap items-center gap-1.5">
    <Badge variant={run.evidence.trust_level === "owner_trusted" ? "success" : "neutral"}>
      {run.evidence.trust_level}
    </Badge>
    <Badge variant={run.evidence.passed ? "success" : "danger"}>
      {run.evidence.passed ? "通过" : `拒绝${run.evidence.reason ? `：${run.evidence.reason}` : ""}`}
    </Badge>
    <span className="font-mono text-caption text-text-muted">{run.evidence.sha256.slice(0, 12)}…</span>
    <CopyButton value={run.evidence.sha256} label="复制证据哈希" toastTitle="已复制证据哈希" text="复制" />
    <a
      className="text-caption underline"
      href={`/api/v1/issues/${encodeURIComponent(run.fingerprint ?? "")}/runs/${encodeURIComponent(run.id)}/evidence`}
      download={`evidence-${run.id}.json`}
    >
      下载证据包
    </a>
  </div>
) : null}
```

（`run.fingerprint` 若 RunDto 无此字段：IssueEvidence 已有 issue 上下文则用其 fingerprint；按实接。下载走同源 cookie 会话，无需额外头。）

- [ ] **Step 4: 前端门禁**

Run: `cd web && npm run typecheck && npm run lint && npm test && npm run build` → 全绿。

---

### Task 12: 文档、追溯、架构与最终门禁

**Files:**
- Modify: `docs/04-decisions.md`（ADR-029）
- Modify: `docs/06-requirements.md`（REQ-010）
- Modify: `docs/10-traceability.md`（矩阵行 DES-029 / ADR-029）
- Modify: `docs/03-architecture.md`（验证证据节）
- Modify: `docs/07-open-items.md`（§D 快照）
- Modify: `scripts/check-arch.py` 已在 Task 2

- [ ] **Step 1: ADR-029**（追加到 docs/04 末尾，格式照既有 ADR）

内容要点：证据与检查同源；拒绝路径也留包；`VerificationRejected` 类型化且文案兼容；包只做如实 trust 标注，不新增信任层；哈希为脱敏后规范字节 sha256；48KB 上限；`pr_url` 以 run 行为准。

- [ ] **Step 2: REQ-010 + 矩阵行**

`docs/06` 需求索引追加：``- `REQ-010`：按问题单留存机器可读可信验证材料（含被拒绝运行），完整性可校验、可按问题单聚合导出。``
`docs/10` 矩阵追加一行（实现/验证证据列写实际文件与测试名，例如 `evidence.rs`、`verify.rs`、`runs.evidence_json`；`evidence pack seal/fit`、`typed rejection`、`v15 migration`、API/CLI/web 测试）。

- [ ] **Step 3: docs/03 / docs/07 更新**（验证证据节补 pack 与拒绝材料；§D 记录实现与验证数据、边界）

- [ ] **Step 4: 最终门禁**

```bash
cargo clippy --no-deps -p nuwa -p shanhaijing --all-targets -- -D warnings
cargo test -p shanhaijing
cargo test -p nuwa --bin nuwa evidence:: verify:: api:: benchmark::historical
cargo test -p nuwa --bin nuwa deliver:: -- --test-threads=1
python scripts/check-arch.py
python scripts/check-traceability.py
cd web && npm run typecheck && npm run lint && npm test && npm run build
```

Expected：全绿；架构输出 “19 个模块”（原 18 + evidence）；追溯输出 “17 requirements, 29 designs, 0 uncovered, 0 orphan, 0 numbering errors”。

- [ ] **Step 5: faux 冒烟复核**（若 Task 8 冒烟与后续改动之间二进制变化，重跑一次换新输出路径）

不提交、不推送；结果汇报给所有者。

---

## Self-Review 记录

- Spec 覆盖：数据模型(T2)、拒绝语义(T3/T4)、持久化 v15+写点(T1/T6/T7)、API/UI/CLI/PR(T9/T11/T10/T6)、边界与测试(T12)、文档(T12)。`pr_url` 偏差已在 Global Constraints 声明。
- 无未定义引用：所有新类型/方法在各任务 Interfaces 中给出签名。
- 已知实现期风险：`ownership.wait` 包装与 `downcast` 穿透（T6）、`all_output_slots` 借用分配写法（T2，若编译器不接受可变借用集，改为逐段内联裁剪）、`RunDto` 无 fingerprint 字段（T11，按 IssueEvidence 现有 props 接）。
