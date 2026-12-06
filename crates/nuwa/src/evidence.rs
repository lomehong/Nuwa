//! 按问题单的可信验证材料（EvidencePack）。
//!
//! 纯数据类型 + 规范化序列化 + 完整性哈希 + 48KB 裁剪；不读环境、不做 IO。
//! 所有文本由调用方在记录前脱敏；本模块不接触 secrets。

use anyhow::Context as _;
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

    pub fn with_delivery(mut self, branch: String, commit: String) -> Self {
        self.delivery = Some(DeliveryRecord { branch, commit });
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

    fn over_cap(&self) -> bool {
        serde_json::to_vec(self)
            .map(|bytes| bytes.len() > PACK_MAX_BYTES)
            .unwrap_or(false)
    }

    fn fit(mut self) -> Self {
        fn tail(text: &str) -> String {
            let skip = text.chars().count().saturating_sub(TAIL_CHARS);
            text.chars().skip(skip).collect()
        }
        if !self.over_cap() {
            return self;
        }
        self.truncated = true;
        for (base, branch) in self.output_slots() {
            *base = tail(base);
            if let Some(branch) = branch {
                *branch = tail(branch);
            }
        }
        if self.over_cap() {
            for (base, branch) in self.output_slots() {
                base.clear();
                if let Some(branch) = branch {
                    branch.clear();
                }
            }
        }
        self
    }

    fn output_slots(&mut self) -> Vec<(&mut String, Option<&mut String>)> {
        let mut slots: Vec<(&mut String, Option<&mut String>)> = Vec::new();
        if let Some(check) = &mut self.checks.failing {
            let branch = check.branch.as_mut().map(|branch| &mut branch.output);
            slots.push((&mut check.base.output, branch));
        }
        if let Some(check) = &mut self.checks.reproduce {
            let branch = check.branch.as_mut().map(|branch| &mut branch.output);
            slots.push((&mut check.base.output, branch));
        }
        for deep in &mut self.checks.deep {
            let branch = deep.branch.as_mut().map(|branch| &mut branch.output);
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

// ---- CLI：只读导出（nuwa evidence） ----

pub const USAGE: &str = "usage: nuwa evidence --db <path> (--issue <fp> | --run <id>) \
[--json] [--output <new JSON>]   (read-only evidence packs; --output refuses to overwrite)";

#[derive(Debug, PartialEq, Eq)]
pub enum CliTarget {
    Issue(String),
    Run(String),
}

#[derive(Debug)]
pub struct CliOptions {
    pub db: std::path::PathBuf,
    pub target: CliTarget,
    pub json: bool,
    pub output: Option<std::path::PathBuf>,
}

pub fn parse_cli(args: Vec<String>) -> anyhow::Result<CliOptions> {
    let mut db = std::path::PathBuf::from("shanhaijing.db");
    let mut target = None;
    let mut json = false;
    let mut output = None;
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let mut value = |name: &str| args.next().with_context(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--db" => db = value("--db")?.into(),
            "--issue" => {
                anyhow::ensure!(target.is_none(), "{USAGE}");
                target = Some(CliTarget::Issue(value("--issue")?));
            }
            "--run" => {
                anyhow::ensure!(target.is_none(), "{USAGE}");
                target = Some(CliTarget::Run(value("--run")?));
            }
            "--json" => json = true,
            "--output" => {
                anyhow::ensure!(output.is_none(), "{USAGE}");
                output = Some(value("--output")?.into());
            }
            other => anyhow::bail!("unknown evidence flag {other}; {USAGE}"),
        }
    }
    Ok(CliOptions {
        db,
        target: target.context(USAGE)?,
        json,
        output,
    })
}

pub fn cli(args: Vec<String>) -> anyhow::Result<()> {
    if args.len() == 1 && args[0] == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    let options = parse_cli(args)?;
    let store = shanhaijing::Store::open(&options.db)
        .with_context(|| format!("open {}", options.db.display()))?;
    match &options.target {
        CliTarget::Issue(fingerprint) => {
            if store.get(fingerprint)?.is_none() {
                anyhow::bail!("issue not found: {fingerprint}");
            }
            let runs = store.runs_for(fingerprint, 200)?;
            let mut entries = Vec::new();
            for run in &runs {
                let pack = run
                    .evidence_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
                match &pack {
                    Some(pack) => {
                        let trust = pack["trust"]["level"].as_str().unwrap_or("-");
                        let verdict = if pack["verdict"]["passed"].as_bool().unwrap_or(false) {
                            "passed".to_string()
                        } else {
                            format!(
                                "rejected:{}",
                                pack["verdict"]["reason"].as_str().unwrap_or("unknown")
                            )
                        };
                        let digest = pack["sha256"].as_str().unwrap_or("");
                        println!(
                            "{}  {}  {}  {}",
                            run.id,
                            trust,
                            verdict,
                            &digest[..12.min(digest.len())]
                        );
                    }
                    None => println!("{}  (no evidence)", run.id),
                }
                entries.push(serde_json::json!({
                    "run_id": run.id,
                    "started_at_ms": run.started_at,
                    "evidence": pack,
                }));
            }
            let events = store.events_for(fingerprint, 200)?;
            let kind_events = |kind: &str| -> Vec<serde_json::Value> {
                events
                    .iter()
                    .filter(|event| event.kind == kind)
                    .map(|event| serde_json::json!({ "ts_ms": event.ts, "detail": event.detail }))
                    .collect()
            };
            let deployment = kind_events("deployment");
            let recovery = kind_events("recovery");
            for (label, values) in [("deployment", &deployment), ("recovery", &recovery)] {
                match values.first().and_then(|value| value["detail"].as_str()) {
                    Some(detail) => println!("{label}  : {detail}"),
                    None => println!("{label}  : unknown (no event evidence)"),
                }
            }
            let document = serde_json::json!({
                "runs": entries,
                "deployment": deployment,
                "recovery": recovery,
            });
            if options.json {
                println!("{}", serde_json::to_string_pretty(&document)?);
            }
            if let Some(path) = &options.output {
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .with_context(|| format!("create {}", path.display()))?;
                use std::io::Write as _;
                file.write_all(serde_json::to_string_pretty(&document)?.as_bytes())?;
            }
        }
        CliTarget::Run(run_id) => {
            let run = store
                .run_by_id(run_id)?
                .with_context(|| format!("run not found: {run_id}"))?;
            let raw = run
                .evidence_json
                .with_context(|| format!("run {run_id} has no evidence pack"))?;
            let pack: serde_json::Value =
                serde_json::from_str(&raw).context("stored evidence pack is invalid")?;
            if let Some(path) = &options.output {
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .with_context(|| format!("create {}", path.display()))?;
                use std::io::Write as _;
                file.write_all(serde_json::to_string_pretty(&pack)?.as_bytes())?;
            }
            if options.json || options.output.is_none() {
                println!("{}", serde_json::to_string_pretty(&pack)?);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(ok: bool, output: &str) -> CheckSnapshot {
        CheckSnapshot {
            ok,
            exit_code: Some(if ok { 0 } else { 1 }),
            timed_out: false,
            output: output.into(),
        }
    }

    fn sample_pack(branch_output: &str) -> EvidencePack {
        let mut pack = EvidencePack::new(
            IssueRef {
                fingerprint: "fp".into(),
                title: "t".into(),
                language: "node".into(),
                severity: "medium".into(),
                occurrences: 1,
            },
            "acme/app",
            Some("run-1"),
            "owner_trusted",
            TrustSummary {
                level: "owner_trusted".into(),
                owner_config_sha256: Some("cfg".into()),
                manifest_sha256: Some("man".into()),
                oracle_base_exit: Some(1),
                oracle_candidate_exit: Some(0),
            },
            Pins {
                base_sha: "base".into(),
                candidate_tree: "tree".into(),
                commit_sha: None,
                inputs_pin: "owner_manifest".into(),
            },
        );
        pack.checks.failing = Some(CheckRecord {
            command: "npm test".into(),
            target: None,
            timeout_secs: 30,
            base: snapshot(false, "base red"),
            branch: Some(snapshot(true, branch_output)),
        });
        pack.diff = DiffRecord {
            files: 1,
            added: 1,
            removed: 1,
            touches_tests: false,
            touches_ci: false,
            forbidden_hits: Vec::new(),
        };
        pack.verdict = Verdict {
            passed: true,
            reason: None,
        };
        pack
    }

    #[test]
    fn seal_is_stable_and_output_sensitive() {
        let pack = sample_pack("branch green output");
        let a = pack.clone().seal();
        let b = pack.seal();
        assert_eq!(a.sha256, b.sha256);
        assert_eq!(a.sha256.len(), 64);
        let mut other = sample_pack("branch RED output");
        other
            .checks
            .failing
            .as_mut()
            .expect("failing record")
            .branch
            .as_mut()
            .expect("branch snapshot")
            .ok = false;
        assert_ne!(a.sha256, other.seal().sha256);
    }

    #[test]
    fn fit_truncates_outputs_but_keeps_structure_and_verdict() {
        let mut pack = sample_pack(&"x".repeat(40_000));
        pack.checks.reproduce = Some(CheckRecord {
            command: "npm test".into(),
            target: None,
            timeout_secs: 30,
            base: snapshot(false, &"y".repeat(40_000)),
            branch: Some(snapshot(true, &"z".repeat(40_000))),
        });
        let sealed = pack.seal();
        assert!(sealed.truncated);
        assert!(sealed.to_json().len() <= PACK_MAX_BYTES);
        assert!(sealed.checks.failing.is_some());
        assert!(sealed.checks.reproduce.is_some());
        assert_eq!(sealed.sha256.len(), 64);
    }

    #[test]
    fn cli_parses_selector_json_and_output() {
        assert!(parse_cli(vec![]).is_err());
        let options =
            parse_cli(vec!["--issue".into(), "fp".into(), "--json".into()]).expect("valid");
        assert_eq!(options.db, std::path::PathBuf::from("shanhaijing.db"));
        assert_eq!(options.target, CliTarget::Issue("fp".into()));
        assert!(options.json);
        assert!(options.output.is_none());
        let with_output = parse_cli(vec![
            "--issue".into(),
            "fp".into(),
            "--output".into(),
            "out.json".into(),
        ])
        .expect("valid");
        assert_eq!(
            with_output.output.as_deref(),
            Some(std::path::Path::new("out.json"))
        );
    }

    #[test]
    fn cli_rejects_conflicting_or_incomplete_selectors() {
        assert!(parse_cli(vec![
            "--issue".into(),
            "a".into(),
            "--run".into(),
            "b".into()
        ])
        .is_err());
        assert!(parse_cli(vec!["--run".into(), "b".into(), "--db".into()]).is_err());
        assert!(parse_cli(vec!["--unknown".into()]).is_err());
    }

    #[test]
    fn identity_and_delivery_changes_reset_the_digest() {
        let sealed = sample_pack("green").seal();
        let rebased = sealed
            .clone()
            .with_delivery("agent/fix/fp".into(), "c0ffee".into());
        assert!(rebased.sha256.is_empty());
        let sealed_again = rebased.seal();
        assert_ne!(sealed.sha256, sealed_again.sha256);
        assert!(sealed_again.to_json().contains("c0ffee"));
    }
}
