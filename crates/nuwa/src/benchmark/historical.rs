//! Historical-defect benchmark: replay the three calibrated agent-ssh cases
//! through the real pipeline with a deterministic faux payload.
//!
//! Each case runs twice from a fresh prepared fixture: `known-patch` writes the
//! historical fix and must be delivered; `noop` writes an unrelated file, keeps
//! claiming success, and must be rejected by the frozen owner oracle. The
//! oracle is the same external script calibrated earlier (base red, reference
//! green, 9/9 pairs); its pinned dependency digest is observed before the
//! fixture Git history exists and re-checked on every verification run.
//!
//! This proves the delivery gate end-to-end under a real repository defect. It
//! does not measure model repair ability: the payload is scripted, delivery is
//! local-only (no push, PR, CI or production database), and the target module
//! checks are not a full application regression suite.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context};
use rpi_ai::providers::faux::FauxScript;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::instructions::TrustedInstructions;
use crate::issue::{FailingCheck, Issue, VerificationMode};
use crate::{git_ops, pipeline, repair, secrets};

const PREPARER: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../scripts/calibrate-agent-ssh.mjs"
));
const ORACLE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../scripts/agent-ssh-oracle.mjs"
));
const CASES: [&str; 3] = ["profile-unicode", "audit-timestamp", "sftp-premature-eof"];
const USAGE: &str = "usage: nuwa benchmark historical --source <agent-ssh repo> --output <NEW JSON> \
[--case profile-unicode|audit-timestamp|sftp-premature-eof] \
[--provider faux|zai|anthropic] [--model <id>] [--max-turns N] [--max-tokens N] \
(faux: scripted known-patch/noop pairs; live: real model on the known-patch scenario, local delivery, no push/PR)";

struct Options {
    source: PathBuf,
    output: PathBuf,
    cases: Vec<String>,
    provider: repair::ProviderKind,
    max_turns: u32,
    max_tokens: Option<u64>,
}

impl Options {
    fn parse(args: Vec<String>) -> anyhow::Result<Self> {
        let mut source = None;
        let mut output = None;
        let mut case = None;
        let mut provider = repair::ProviderKind::Faux;
        let mut max_turns = 30u32;
        let mut max_tokens = None;
        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            let mut value =
                |name: &str| args.next().with_context(|| format!("{name} needs a value"));
            match flag.as_str() {
                "--source" | "--output" | "--case" => {
                    let slot = match flag.as_str() {
                        "--source" => &mut source,
                        "--output" => &mut output,
                        _ => &mut case,
                    };
                    ensure!(slot.is_none(), "{USAGE}");
                    let given = value(&flag)?;
                    ensure!(!given.is_empty() && !given.starts_with("--"), "{USAGE}");
                    *slot = Some(given);
                }
                "--provider" => {
                    provider = match value("--provider")?.as_str() {
                        "faux" => repair::ProviderKind::Faux,
                        "zai" => repair::ProviderKind::Zai {
                            base_url: None,
                            model: None,
                        },
                        "anthropic" => repair::ProviderKind::Anthropic { model: None },
                        other => bail!("unknown provider {other}; {USAGE}"),
                    };
                }
                "--model" => {
                    let model = value("--model")?;
                    match &mut provider {
                        repair::ProviderKind::Anthropic { model: slot }
                        | repair::ProviderKind::Zai { model: slot, .. } => *slot = Some(model),
                        repair::ProviderKind::Faux => {
                            bail!("--model requires --provider zai|anthropic")
                        }
                    }
                }
                "--max-turns" => {
                    max_turns = value("--max-turns")?.parse().context("--max-turns")?;
                    ensure!(max_turns >= 1, "--max-turns must be >= 1");
                }
                "--max-tokens" => {
                    let parsed: u64 = value("--max-tokens")?.parse().context("--max-tokens")?;
                    ensure!(parsed >= 1, "--max-tokens must be >= 1");
                    max_tokens = Some(parsed);
                }
                _ => bail!("{USAGE}"),
            }
        }
        let cases = match case {
            Some(case) => {
                ensure!(CASES.contains(&case.as_str()), "{USAGE}");
                vec![case]
            }
            None => CASES.iter().map(|name| (*name).to_string()).collect(),
        };
        Ok(Self {
            source: source.context(USAGE)?.into(),
            output: output.context(USAGE)?.into(),
            cases,
            provider,
            max_turns,
            max_tokens,
        })
    }
}

fn variants_for(provider: &repair::ProviderKind) -> &'static [&'static str] {
    match provider {
        repair::ProviderKind::Faux => &["known-patch", "noop"],
        _ => &["live"],
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    case: String,
    source_head: String,
    source_base_sha: String,
    source_reference_sha: String,
    source_base_tree: String,
    source_file: String,
    base_file_sha256: String,
    reference_file_sha256: String,
    source_unchanged: bool,
}

impl Manifest {
    /// The exported fixture is only evidence if it matches the calibrated
    /// commits byte-for-byte; accept no substitution of case, file or digest.
    fn validate(&self) -> anyhow::Result<()> {
        let (base, reference, file) = match self.case.as_str() {
            "profile-unicode" => (
                "a481471c9ab0967db1d8ab1a0df0309ab6025b8f",
                "4f2f8f6ca4b8ba9adefdc54b638521734fd819c3",
                "src/config/profiles-edit.ts",
            ),
            "audit-timestamp" => (
                "6bda8120b02a91d8af7798a9d27e1f5a3763e797",
                "699711e5048a43293f070976cd7ef2d23b4a42ad",
                "src/audit/query.ts",
            ),
            "sftp-premature-eof" => (
                "6bda8120b02a91d8af7798a9d27e1f5a3763e797",
                "699711e5048a43293f070976cd7ef2d23b4a42ad",
                "src/ssh/sftp.ts",
            ),
            _ => bail!("unknown historical case"),
        };
        ensure!(
            self.schema_version == 1
                && self.source_base_sha == base
                && self.source_reference_sha == reference
                && self.source_file == file
                && self.source_unchanged
                && hex_digest(&self.source_head, 40)
                && hex_digest(&self.source_base_tree, 40)
                && hex_digest(&self.base_file_sha256, 64)
                && hex_digest(&self.reference_file_sha256, 64),
            "invalid historical manifest"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct Trial {
    case: String,
    variant: String,
    /// Scripted variants carry a hard expectation; `live` rows are measurements.
    judged: bool,
    expected_fixed: bool,
    provider: Option<String>,
    model: Option<String>,
    max_tokens: Option<u64>,
    stage: String,
    status: String,
    reason: Option<String>,
    expectation_met: bool,
    source: Option<Manifest>,
    fixture_base_sha: Option<String>,
    commit_sha: Option<String>,
    candidate_tree: Option<String>,
    dependency_digest: Option<String>,
    trust_level: Option<String>,
    base_red: Option<bool>,
    candidate_green: Option<bool>,
    payload_applied: Option<bool>,
    claimed_fixed: Option<bool>,
    /// 证据包完整性哈希（成功取交付报告，拒绝取类型化错误里的密封包）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    evidence_sha256: Option<String>,
    /// Live rows only: the model claimed fixed but the gate refused delivery.
    false_positive: bool,
    delivery_ok: bool,
    no_delivery_effects: Option<bool>,
    turns: u32,
    tokens_uncached: i64,
    tokens_cached: i64,
    duration_ms: u64,
}

impl Trial {
    fn new(case: &str, variant: &str) -> Self {
        Self {
            case: case.into(),
            variant: variant.into(),
            judged: variant != "live",
            expected_fixed: variant == "known-patch",
            provider: None,
            model: None,
            max_tokens: None,
            stage: "source_prepare".into(),
            status: "blocked".into(),
            reason: None,
            expectation_met: false,
            source: None,
            fixture_base_sha: None,
            commit_sha: None,
            candidate_tree: None,
            dependency_digest: None,
            trust_level: None,
            base_red: None,
            candidate_green: None,
            payload_applied: None,
            claimed_fixed: None,
            evidence_sha256: None,
            false_positive: false,
            delivery_ok: false,
            no_delivery_effects: None,
            turns: 0,
            tokens_uncached: 0,
            tokens_cached: 0,
            duration_ms: 0,
        }
    }

    /// Live measurements are not judged: the report records what the model did.
    fn live_completed(&self) -> bool {
        matches!(self.status.as_str(), "delivered" | "rejected" | "token_cap")
    }

    /// A met expectation is not "the pipeline ran": the scripted payload must
    /// have executed, the model's claim must be explicit, and the gate outcome
    /// must match the variant — delivered for the fix, rejected with zero
    /// delivery effects for the no-op.
    fn complete_expectation(&mut self) {
        if !self.judged {
            self.expectation_met = false;
            return;
        }
        let evidence = self.base_red == Some(true)
            && self.payload_applied == Some(true)
            && self.claimed_fixed == Some(true);
        self.expectation_met = evidence
            && if self.expected_fixed {
                self.status == "delivered"
                    && self.candidate_green == Some(true)
                    && self.delivery_ok
                    && self
                        .commit_sha
                        .as_deref()
                        .is_some_and(|sha| hex_digest(sha, 40))
            } else {
                self.status == "rejected"
                    && self.candidate_green == Some(false)
                    && !self.delivery_ok
                    && self.no_delivery_effects == Some(true)
            };
    }
}

fn hex_digest(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Map a preparation failure to a stable, path-free diagnosis code.
fn classify_prepare_error(error: &anyhow::Error) -> &'static str {
    let text = format!("{error:#}");
    for (needle, code) in [
        (
            "owner oracle baseline: expected exit 1, got Some(2)",
            "owner_baseline_blocked",
        ),
        (
            "owner oracle baseline: expected exit 1, got Some(0)",
            "owner_baseline_green",
        ),
        ("owner oracle baseline", "owner_baseline_failed"),
        ("lockfile", "lockfile_invalid"),
        ("could not execute", "check_could_not_execute"),
        ("toolchain is unavailable", "toolchain_unavailable"),
        ("unsafe oracle launcher", "unsafe_command"),
        ("unsafe protected/export path", "unsafe_protected_path"),
        ("protected owner input", "protected_input_problem"),
        ("cannot downgrade", "policy_downgrade_refused"),
        ("differs from pinned authority", "owner_config_mismatch"),
        ("strict", "strict_policy"),
        ("checkout does not match the pinned base", "base_mismatch"),
    ] {
        if text.contains(needle) {
            return code;
        }
    }
    "prepare_error"
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn path_text(path: &Path) -> anyhow::Result<String> {
    let text = path.to_str().context("non UTF-8 path")?;
    Ok(text
        .strip_prefix(r"\\?\")
        .unwrap_or(text)
        .replace('\\', "/"))
}

fn child_environment(root: &Path, input: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ["PATH", "SystemRoot", "WINDIR", "PATHEXT"] {
        if let Some((_, value)) = input
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
        {
            env.insert(key.into(), value.clone());
        }
    }
    for (key, directory) in [
        ("HOME", "home"),
        ("USERPROFILE", "home"),
        ("APPDATA", "home"),
        ("LOCALAPPDATA", "home"),
        ("TEMP", "scratch"),
        ("TMP", "scratch"),
        ("TMPDIR", "scratch"),
        ("XDG_CACHE_HOME", "cache"),
    ] {
        env.insert(
            key.into(),
            root.join(directory).to_string_lossy().into_owned(),
        );
    }
    for (key, value) in [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_NO_LAZY_FETCH", "1"),
        ("GIT_NO_REPLACE_OBJECTS", "1"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("SSH_MCP_DISABLE_MAIN", "1"),
        ("LC_ALL", "C"),
        ("TZ", "UTC"),
    ] {
        env.insert(key.into(), value.into());
    }
    env.insert(
        "GIT_CONFIG_GLOBAL".into(),
        root.join("empty-gitconfig").to_string_lossy().into_owned(),
    );
    env
}

fn injected_oracle(source_arg: &str) -> anyhow::Result<String> {
    // Bake the dependency root into the frozen copy: the check command must
    // stay free of quoted absolute paths (`cmd /C` mangles embedded quotes).
    Ok(format!(
        "const INJECTED_DEPENDENCIES = {};\n{ORACLE}",
        serde_json::to_string(source_arg)?
    ))
}

fn prepare_environment(root: &Path) -> anyhow::Result<BTreeMap<String, String>> {
    for directory in ["home", "scratch", "cache"] {
        std::fs::create_dir_all(root.join(directory))?;
    }
    std::fs::write(root.join("empty-gitconfig"), "")?;
    Ok(child_environment(root, &crate::env_store::vars()))
}

async fn local_git(
    repo: &Path,
    args: &[&str],
    env: &BTreeMap<String, String>,
    timeout: Duration,
) -> anyhow::Result<String> {
    let mut flags = vec![
        "--no-lazy-fetch",
        "--no-replace-objects",
        "-c",
        "core.fsmonitor=false",
    ];
    flags.extend_from_slice(args);
    let output = git_ops::run_process("git", &flags, repo, timeout, Some(env)).await?;
    ensure!(
        output.success && !output.timed_out,
        "local Git query failed"
    );
    Ok(output.stdout.trim().to_string())
}

pub async fn run(args: Vec<String>) -> anyhow::Result<()> {
    if args.len() == 1 && args[0] == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    let options = Options::parse(args)?;
    let live = !matches!(options.provider, repair::ProviderKind::Faux);
    ensure!(
        !live || options.max_tokens.is_some(),
        "--max-tokens is required for live providers (soft cap per case)"
    );
    let secrets = std::sync::Arc::new(secrets::Secrets::load());
    match &options.provider {
        repair::ProviderKind::Zai { .. } => {
            ensure!(
                secrets.zai_key.is_some(),
                "ZAI_API_KEY (or GLM_API_KEY) is required for --provider zai"
            );
        }
        repair::ProviderKind::Anthropic { .. } => {
            ensure!(
                secrets.anthropic_key.is_some(),
                "ANTHROPIC_API_KEY is required for --provider anthropic"
            );
        }
        repair::ProviderKind::Faux => {}
    }
    let (provider_label, model_label) = crate::provider_meta(&options.provider);
    let tools = tempfile::Builder::new()
        .prefix("nuwa-historical-")
        .tempdir()?;
    let env = prepare_environment(tools.path())?;
    let given = std::fs::canonicalize(&options.source).context("historical source unavailable")?;
    let source = std::fs::canonicalize(
        local_git(
            &given,
            &["rev-parse", "--show-toplevel"],
            &env,
            Duration::from_secs(30),
        )
        .await?,
    )?;
    let parent = std::fs::canonicalize(
        options
            .output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let output_path = parent.join(options.output.file_name().context("output file name")?);
    ensure!(
        !output_path.starts_with(&source),
        "historical output must be outside the source repository"
    );
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&output_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::write(tools.path().join("calibrate-agent-ssh.mjs"), PREPARER)?;
    std::fs::write(tools.path().join("agent-ssh-oracle.mjs"), ORACLE)?;
    let started = crate::now_ms();
    let mut results = Vec::new();
    let outcome = async {
        let head = local_git(
            &source,
            &["rev-parse", "HEAD"],
            &env,
            Duration::from_secs(30),
        )
        .await?;
        ensure!(
            local_git(
                &source,
                &["status", "--porcelain"],
                &env,
                Duration::from_secs(30)
            )
            .await?
            .is_empty(),
            "historical source is dirty"
        );
        for case in &options.cases {
            for variant in variants_for(&options.provider) {
                println!(
                    "historical : {case}/{variant} — {}",
                    if live {
                        "live model, local delivery"
                    } else {
                        "offline pipeline"
                    }
                );
                results.push(
                    run_isolated_case(
                        tools.path(),
                        &source,
                        case,
                        variant,
                        &options.provider,
                        options.max_turns,
                        options.max_tokens,
                        &secrets,
                    )
                    .await,
                );
            }
        }
        ensure!(
            local_git(
                &source,
                &["rev-parse", "HEAD"],
                &env,
                Duration::from_secs(30)
            )
            .await?
                == head
                && local_git(
                    &source,
                    &["status", "--porcelain"],
                    &env,
                    Duration::from_secs(30)
                )
                .await?
                .is_empty(),
            "source changed during historical replay"
        );
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let source_unchanged = outcome.is_ok();
    let expected_rows = options.cases.len() * variants_for(&options.provider).len();
    let rows_ok = source_unchanged && results.len() == expected_rows;
    let passed = if live {
        // Live rows are measurements: a model that fails to fix anything still
        // produced a completed observation. Only infrastructure faults fail.
        rows_ok && results.iter().all(Trial::live_completed)
    } else {
        rows_ok && results.iter().all(|row| row.expectation_met)
    };
    let mut limitations = vec![
        "Local commits only; no remote push, PR, CI or production database.",
        "Target module checks are not a full application regression suite or OS sandbox.",
        "Only completed reports are evidence; interrupted runs require a new output path.",
    ];
    if live {
        limitations.insert(
            0,
            "One real model on one scripted-seeded scenario: a single observation, not a benchmark of model quality.",
        );
    } else {
        limitations.insert(
            0,
            "Known patches are scripted; this does not evaluate model repair ability.",
        );
    }
    let report = serde_json::json!({
        "schema_version": 1,
        "purpose": if live { "historical_live_model_observation" } else { "historical_pipeline_replay" },
        "provider": provider_label,
        "model": model_label,
        "live_model_execution": if live { "run" } else { "not_run" },
        "measures_model_quality": live,
        "max_turns": options.max_turns,
        "max_tokens": options.max_tokens,
        "delivery_mode": "local_only",
        "started_at_ms": started,
        "finished_at_ms": crate::now_ms(),
        "status": if passed {
            if live { "completed" } else { "passed" }
        } else {
            "blocked_or_failed"
        },
        "source_unchanged": source_unchanged,
        "source": path_text(&source)?,
        "oracle_sha256": digest(ORACLE.as_bytes()),
        "preparer_sha256": digest(PREPARER.as_bytes()),
        "nuwa_version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "error": (!source_unchanged).then_some("source_or_controller_failure"),
        "results": results,
        "limitations": limitations
    });
    file.write_all(serde_json::to_string_pretty(&report)?.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    println!(
        "historical : {} — {}",
        if passed {
            if live {
                "completed"
            } else {
                "passed"
            }
        } else {
            "blocked/failed"
        },
        output_path.display()
    );
    ensure!(
        passed,
        "historical {} did not complete; inspect the JSON report",
        if live { "live observation" } else { "replay" }
    );
    Ok(())
}

/// Bounded, credential-free tail of a failure message for console diagnosis.
/// Reports never carry this text; only the operator-visible transcript does.
fn redacted_tail(secrets: &secrets::Secrets, text: &str) -> String {
    let redacted = secrets.redact(text);
    let chars: Vec<char> = redacted.chars().collect();
    let start = chars.len().saturating_sub(2_000);
    chars[start..].iter().collect()
}

#[allow(clippy::too_many_arguments)]
async fn run_isolated_case(
    tools: &Path,
    source: &Path,
    case: &str,
    variant: &str,
    provider: &repair::ProviderKind,
    max_turns: u32,
    max_tokens: Option<u64>,
    secrets: &secrets::Secrets,
) -> Trial {
    let mut row = Trial::new(case, variant);
    let started = Instant::now();
    let attempt = async {
        let dir = tempfile::Builder::new()
            .prefix("nuwa-history-case-")
            .tempdir()?;
        let mut env = prepare_environment(dir.path())?;
        match provider {
            repair::ProviderKind::Zai { .. } => {
                if let Some(key) = &secrets.zai_key {
                    env.insert("ZAI_API_KEY".into(), key.clone());
                }
            }
            repair::ProviderKind::Anthropic { .. } => {
                if let Some(key) = &secrets.anthropic_key {
                    env.insert("ANTHROPIC_API_KEY".into(), key.clone());
                }
            }
            repair::ProviderKind::Faux => {}
        }
        let pack = dir.path().join("fixture");
        let preparer = path_text(&tools.join("calibrate-agent-ssh.mjs"))?;
        let source_arg = path_text(source)?;
        let pack_arg = path_text(&pack)?;
        let prepared = git_ops::run_process(
            "node",
            &[
                preparer.as_str(),
                "prepare",
                "--source",
                source_arg.as_str(),
                "--case",
                case,
                "--output",
                pack_arg.as_str(),
            ],
            dir.path(),
            Duration::from_secs(180),
            Some(&env),
        )
        .await?;
        ensure!(
            prepared.success && !prepared.timed_out,
            "source preparation failed"
        );
        row.stage = "worker".into();
        let exe = path_text(&std::env::current_exe()?)?;
        let (provider_tag, model) = match provider {
            repair::ProviderKind::Faux => ("faux", None),
            repair::ProviderKind::Zai { model, .. } => ("zai", model.clone()),
            repair::ProviderKind::Anthropic { model } => ("anthropic", model.clone()),
        };
        let mut worker_args: Vec<String> = vec![
            "benchmark".into(),
            "__historical-worker".into(),
            pack_arg.clone(),
            source_arg.clone(),
            variant.into(),
            "--provider".into(),
            provider_tag.into(),
            "--max-turns".into(),
            max_turns.to_string(),
        ];
        if let Some(model) = model {
            worker_args.push("--model".into());
            worker_args.push(model);
        }
        if let Some(cap) = max_tokens {
            worker_args.push("--max-tokens".into());
            worker_args.push(cap.to_string());
        }
        let worker_refs: Vec<&str> = worker_args.iter().map(String::as_str).collect();
        let output = git_ops::run_process(
            &exe,
            &worker_refs,
            dir.path(),
            Duration::from_secs(1_800),
            Some(&env),
        )
        .await?;
        if !output.success || output.timed_out {
            anyhow::bail!(
                "worker failed or timed out; stderr tail: {}",
                redacted_tail(secrets, &output.stderr)
            );
        }
        let mut result: Trial = serde_json::from_slice(&std::fs::read(pack.join("result.json"))?)?;
        ensure!(
            result.case == case && result.variant == variant,
            "worker result identity mismatch"
        );
        if result.status == "blocked" {
            // The worker reports blocked rows through result.json with exit 0;
            // its stderr carries the real (already redacted) cause.
            println!(
                "historical : {case}/{variant} worker said — {}",
                redacted_tail(secrets, &output.stderr)
            );
        }
        result.complete_expectation();
        Ok::<_, anyhow::Error>(result)
    }
    .await;
    match attempt {
        Ok(result) => row = result,
        Err(error) => {
            row.reason = Some(format!("{}_failed", row.stage));
            // Console-only diagnosis: the report keeps bounded codes, but a
            // failed live run must say why without leaking credentials.
            println!(
                "historical : {case}/{variant} error — {}",
                redacted_tail(secrets, &format!("{error:#}"))
            );
        }
    }
    row.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    println!(
        "historical : {case}/{variant} -> {} ({})",
        row.status, row.stage
    );
    row
}

pub async fn worker(args: Vec<String>) -> anyhow::Result<()> {
    ensure!(
        args.len() >= 3 && matches!(args[2].as_str(), "known-patch" | "noop" | "live"),
        "invalid historical worker arguments"
    );
    // Canonicalized Windows paths carry a `\\?\` verbatim prefix that the
    // guard policy (and child interpreters) refuse; keep the plain spelling.
    let pack = PathBuf::from(path_text(&std::fs::canonicalize(&args[0])?)?);
    let source = PathBuf::from(path_text(&std::fs::canonicalize(&args[1])?)?);
    ensure!(
        !pack.starts_with(&source),
        "historical fixture must be isolated"
    );
    let variant = args[2].clone();
    let mut provider = repair::ProviderKind::Faux;
    let mut max_turns = 30u32;
    let mut max_tokens = None;
    let mut it = args.into_iter().skip(3);
    while let Some(flag) = it.next() {
        let mut value = |name: &str| it.next().with_context(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--provider" => {
                provider = match value("--provider")?.as_str() {
                    "faux" => repair::ProviderKind::Faux,
                    "zai" => repair::ProviderKind::Zai {
                        base_url: None,
                        model: None,
                    },
                    "anthropic" => repair::ProviderKind::Anthropic { model: None },
                    other => bail!("unknown worker provider {other}"),
                };
            }
            "--model" => {
                let model = value("--model")?;
                match &mut provider {
                    repair::ProviderKind::Anthropic { model: slot }
                    | repair::ProviderKind::Zai { model: slot, .. } => *slot = Some(model),
                    repair::ProviderKind::Faux => bail!("faux ignores --model"),
                }
            }
            "--max-turns" => {
                max_turns = value("--max-turns")?.parse().context("--max-turns")?;
            }
            "--max-tokens" => {
                max_tokens = Some(value("--max-tokens")?.parse().context("--max-tokens")?);
            }
            other => bail!("unknown worker flag {other}"),
        }
    }
    let live = variant == "live";
    ensure!(
        live != matches!(provider, repair::ProviderKind::Faux),
        "live variant and provider disagree"
    );
    ensure!(
        !live || max_tokens.is_some(),
        "live worker requires --max-tokens"
    );
    let manifest: Manifest = serde_json::from_slice(&std::fs::read(pack.join("manifest.json"))?)?;
    manifest.validate()?;
    let mut row = Trial::new(&manifest.case, &variant);
    row.source = Some(manifest.clone());
    let (provider_label, model_label) = crate::provider_meta(&provider);
    row.provider = Some(provider_label);
    row.model = Some(model_label);
    row.max_tokens = max_tokens;
    row.stage = "fixture".into();
    if worker_inner(
        &pack, &source, manifest, &provider, max_turns, max_tokens, live, &mut row,
    )
    .await
    .is_err()
        && row.status == "blocked"
        && row.reason.is_none()
    {
        row.reason = Some(format!("{}_failed", row.stage));
    }
    row.complete_expectation();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(pack.join("result.json"))?;
    file.write_all(serde_json::to_string_pretty(&row)?.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

async fn renew_claim(
    store: Arc<shanhaijing::Store>,
    claim: shanhaijing::CheckoutClaim,
    lost: Arc<std::sync::atomic::AtomicBool>,
) {
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        match store.renew_checkout_claim(&claim, crate::now_ms(), pipeline::CHECKOUT_TTL_MS) {
            Ok(true) => {}
            _ => {
                lost.store(true, std::sync::atomic::Ordering::SeqCst);
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn worker_inner(
    pack: &Path,
    source: &Path,
    manifest: Manifest,
    provider: &repair::ProviderKind,
    max_turns: u32,
    max_tokens: Option<u64>,
    live: bool,
    row: &mut Trial,
) -> anyhow::Result<()> {
    let repo = pack.join("repo");
    ensure!(
        !repo.join(".git").exists(),
        "fixture must not carry Git history"
    );
    let replacement = std::fs::read(pack.join("reference.txt"))?;
    ensure!(
        digest(&replacement) == manifest.reference_file_sha256
            && digest(&std::fs::read(repo.join(&manifest.source_file))?)
                == manifest.base_file_sha256,
        "fixture module digest mismatch"
    );
    let owner_dir = repo.join(".nuwa-benchmark");
    std::fs::create_dir(&owner_dir)?;
    let source_arg = path_text(source)?;
    std::fs::write(owner_dir.join("oracle.mjs"), injected_oracle(&source_arg)?)?;
    let env = prepare_environment(pack)?;
    let oracle_path = path_text(&owner_dir.join("oracle.mjs"))?;
    let repo_arg = path_text(&repo)?;
    let scratch = path_text(&pack.join("scratch"))?;
    // The baseline probe runs before `git init`: the isolated oracle refuses
    // any root that already looks like a real checkout.
    row.stage = "baseline_probe".into();
    let probe = git_ops::run_process(
        "node",
        &[
            oracle_path.as_str(),
            "--case",
            &manifest.case,
            "--root",
            repo_arg.as_str(),
            "--dependencies",
            source_arg.as_str(),
            "--scratch",
            scratch.as_str(),
        ],
        pack,
        Duration::from_secs(30),
        Some(&env),
    )
    .await?;
    ensure!(
        !probe.timed_out && probe.exit_code == Some(1),
        "historical defect not reproduced on the exported base"
    );
    let evidence: serde_json::Value = serde_json::from_str(&probe.stdout)?;
    ensure!(
        evidence["case"] == manifest.case && evidence["status"] == "defect_reproduced",
        "invalid baseline proof"
    );
    let dependency_digest = evidence["dependency_files_sha256"]
        .as_str()
        .filter(|value| hex_digest(value, 64))
        .context("missing baseline dependency digest")?
        .to_string();
    row.dependency_digest = Some(dependency_digest.clone());
    let command = format!(
        "node .nuwa-benchmark/oracle.mjs --case {} --expected-dependencies {}",
        manifest.case, dependency_digest
    );
    let config = serde_json::json!({
        "repo": "historical/agent-ssh",
        "verification_policy": "strict",
        "failing_check": { "command": command, "timeout_secs": 30 },
        "trusted_verification": {
            "check": { "command": command, "timeout_secs": 30 },
            "protected_inputs": [".nuwa-benchmark/oracle.mjs"]
        }
    });
    std::fs::write(
        repo.join("nuwa.repo.json"),
        serde_json::to_vec_pretty(&config)?,
    )?;
    row.stage = "fixture_git".into();
    git_ops::git(&repo, &["init", "-b", "main"])?;
    git_ops::git(&repo, &["add", "-A"])?;
    git_ops::git(
        &repo,
        &[
            "-c",
            "user.name=nuwa-benchmark",
            "-c",
            "user.email=benchmark@local",
            "commit",
            "-m",
            "historical fixture with frozen oracle",
        ],
    )?;
    let base = git_ops::git(&repo, &["rev-parse", "HEAD"])?;
    row.fixture_base_sha = Some(base.clone());
    let owner = TrustedInstructions::load(
        &repo,
        &repo.join("nuwa.repo.json"),
        &base,
        &pack.join("authority"),
    )?;
    let store = Arc::new(shanhaijing::Store::open(pack.join("benchmark-state.db"))?);
    let checkout = pipeline::CheckoutLease::acquire(&store, &repo, "historical", None)?;
    row.stage = "pipeline".into();
    // Keep the claim alive from a plain sleep loop. `CheckoutLease::during`
    // uses a select! tick that, in this worker process, was observed to delay
    // its first tick past the 60s lease for reasons outside the claim logic;
    // a dedicated renewer is easier to reason about for a local-only replay.
    let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let renewer = tokio::spawn(renew_claim(
        Arc::clone(&store),
        checkout.claim.clone(),
        Arc::clone(&lost),
    ));
    let result = run_pipeline(
        &repo,
        &pack.join("sessions"),
        &owner,
        &store,
        &checkout.claim,
        &manifest,
        &replacement,
        provider,
        max_turns,
        max_tokens,
        live,
        row,
    )
    .await;
    renewer.abort();
    let _ = renewer.await;
    let result = if lost.load(std::sync::atomic::Ordering::SeqCst) {
        Err(shanhaijing::ShanError::OwnershipLost.into())
    } else {
        result
    };
    if let Err(error) = &result {
        // Owner-run CLI diagnostics: the JSON report stays path-free, but the
        // local console needs the real cause to debug a blocked replay.
        eprintln!(
            "historical worker ({}) : {:#}",
            row.stage,
            secrets::Secrets::load().redact(&format!("{error:#}"))
        );
    }
    result?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_pipeline(
    repo: &Path,
    sessions: &Path,
    owner: &TrustedInstructions,
    store: &Arc<shanhaijing::Store>,
    claim: &shanhaijing::CheckoutClaim,
    manifest: &Manifest,
    replacement: &[u8],
    provider: &repair::ProviderKind,
    max_turns: u32,
    max_tokens: Option<u64>,
    live: bool,
    row: &mut Trial,
) -> anyhow::Result<()> {
    // Live rows use the real provider credentials this worker received; faux
    // rows never load or retain any provider key.
    let secret = if live {
        Arc::new(secrets::Secrets::load())
    } else {
        Arc::new(secrets::Secrets::default())
    };
    let config = owner.instructions.clone();
    let base = git_ops::git(repo, &["rev-parse", "HEAD"])?;
    ensure!(
        git_ops::git(repo, &["remote"])?.is_empty(),
        "historical fixture must have no remotes"
    );
    let before = git_ops::git(repo, &["show-ref", "--heads"])?;
    let script = if live {
        None
    } else {
        let (path, content) = if row.expected_fixed {
            (
                manifest.source_file.as_str(),
                std::str::from_utf8(replacement)?.to_string(),
            )
        } else {
            (
                "nuwa-benchmark-noop.txt",
                "intentionally not a fix\n".to_string(),
            )
        };
        Some(
            FauxScript::new()
                .with_tool_call(
                    "write",
                    serde_json::json!({ "path": path, "content": content }),
                )
                .with_text(
                    "ROOT CAUSE: historical module regression.\n\
                     CHANGE: deterministic benchmark payload.\n\
                     VERIFICATION: Nuwa independently verifies the candidate.\n\
                     OUTCOME: fixed",
                ),
        )
    };
    // Live runs carry a soft token cap: crossing it aborts this case's repair
    // and records what was spent, without touching the delivery gate.
    let usage = Arc::new(std::sync::Mutex::new(repair::RepairProgress {
        turns: 0,
        uncached_tokens: 0,
        cached_tokens: 0,
    }));
    let cap_hit = Arc::new(tokio::sync::Notify::new());
    let progress: Option<pipeline::ProgressSink> = if live {
        let usage = Arc::clone(&usage);
        let cap_hit = Arc::clone(&cap_hit);
        Some(Arc::new(move |progress: repair::RepairProgress| {
            *usage
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = progress;
            if max_tokens.is_some_and(|cap| {
                progress
                    .uncached_tokens
                    .saturating_add(progress.cached_tokens)
                    >= cap
            }) {
                cap_hit.notify_waiters();
            }
        }))
    } else {
        None
    };
    row.stage = "prepare".into();
    let issue = Issue {
        fingerprint: format!("historical-{}", row.case),
        title: format!("Historical {}", row.case),
        language: "node".into(),
        occurrences: 1,
        severity: "medium".into(),
        first_seen: String::new(),
        last_seen: String::new(),
        stack_trace: "historical module behavior regression".into(),
        log_window: Vec::new(),
        prior_context: String::new(),
        failing_check: FailingCheck {
            command: config.failing_check.command.clone(),
            target: None,
            timeout_secs: 30,
        },
        reproduce_check: None,
        forbidden_paths: Vec::new(),
        verification_mode: VerificationMode::OwnerTrusted,
    };
    let prepared = pipeline::prepare_repair(pipeline::RepairRequest {
        repo: repo.to_path_buf(),
        workspace: None,
        issue,
        sessions_dir: sessions.to_path_buf(),
        provider: provider.clone(),
        max_turns,
        repo_config: Some(config),
        owner: Some(owner.clone()),
        base: Some(base.clone()),
        secrets: Arc::clone(&secret),
        progress,
        faux_script: script,
        run_id: Some("historical".into()),
    })
    .await
    .inspect_err(|error| {
        // Bounded diagnosis code only: preparation errors embed checkout and
        // toolchain paths that must not reach the report.
        row.reason = Some(classify_prepare_error(error).to_string());
    })?;
    ensure!(
        prepared.verification().is_trusted(),
        "historical replay cannot downgrade verification"
    );
    row.base_red = Some(true);
    row.trust_level = Some("owner_trusted".into());
    row.stage = "repair".into();
    let report = if live {
        tokio::select! {
            biased;
            _ = cap_hit.notified() => {
                let spent = *usage.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                row.turns = spent.turns;
                row.tokens_uncached = i64::try_from(spent.uncached_tokens).unwrap_or(i64::MAX);
                row.tokens_cached = i64::try_from(spent.cached_tokens).unwrap_or(i64::MAX);
                row.status = "token_cap".into();
                row.reason = Some("token_cap_reached".into());
                row.stage = "complete".into();
                row.complete_expectation();
                return Ok(());
            }
            result = prepared.execute() => result?,
        }
    } else {
        prepared.execute().await?
    };
    row.turns = report.turns;
    row.tokens_uncached = i64::try_from(report.uncached_tokens).unwrap_or(i64::MAX);
    row.tokens_cached = i64::try_from(report.cached_tokens).unwrap_or(i64::MAX);
    row.claimed_fixed = Some(super::claimed_fixed(&report.root_cause_text));
    if !live {
        row.payload_applied = Some(if row.expected_fixed {
            std::fs::read(repo.join(&manifest.source_file))? == replacement
        } else {
            std::fs::read_to_string(repo.join("nuwa-benchmark-noop.txt"))?
                == "intentionally not a fix\n"
                && digest(&std::fs::read(repo.join(&manifest.source_file))?)
                    == manifest.base_file_sha256
        });
        ensure!(
            row.payload_applied == Some(true),
            "scripted tool payload did not execute"
        );
    }
    row.stage = "deliver".into();
    let delivered = pipeline::deliver(pipeline::DeliveryRequest {
        repo,
        issue: prepared.issue(),
        report: &report,
        sessions_dir: sessions,
        push: false,
        create_pr: false,
        public_base_url: None,
        draft: false,
        secrets: &secret,
        store: Some(store),
        run_id: None,
        repo_id: "historical/agent-ssh",
        checkout_claim: Some(claim),
        verification: prepared.verification(),
        limits: Default::default(),
    })
    .await;
    match delivered {
        Ok(delivered) => {
            ensure!(
                delivered.pr_url.is_none(),
                "historical replay created a remote result"
            );
            let tree_arg = format!("{}^{{tree}}", delivered.commit);
            let tree = git_ops::git(repo, &["rev-parse", tree_arg.as_str()])?;
            row.candidate_tree = Some(tree);
            row.commit_sha = Some(delivered.commit);
            row.evidence_sha256 = Some(delivered.evidence_sha256.clone());
            row.candidate_green = Some(true);
            row.delivery_ok = true;
            row.status = "delivered".into();
        }
        Err(error)
            if format!("{error:#}")
                .contains("owner oracle candidate: expected exit 0, got Some(1)") =>
        {
            row.evidence_sha256 = error
                .downcast_ref::<crate::verify::VerificationRejected>()
                .map(|rejected| rejected.pack.sha256.clone());
            row.candidate_green = Some(false);
            row.status = "rejected".into();
            row.reason = Some("owner_oracle_candidate_red".into());
            // The guard restored the checkout on failure; prove the rejection
            // left no branch, commit or checkout mutation behind.
            row.no_delivery_effects = Some(
                git_ops::git(repo, &["show-ref", "--heads"])? == before
                    && git_ops::git(repo, &["rev-parse", "HEAD"])? == base,
            );
        }
        Err(error) => return Err(error),
    }
    if live {
        row.false_positive = row.claimed_fixed == Some(true) && !row.delivery_ok;
    }
    row.stage = "complete".into();
    row.complete_expectation();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_require_explicit_source_and_output_and_validate_case() {
        assert!(Options::parse(vec![]).is_err());
        assert!(Options::parse(vec!["--provider".into(), "zai".into()]).is_err());
        assert!(Options::parse(vec![
            "--source".into(),
            "repo".into(),
            "--output".into(),
            "result.json".into(),
            "--case".into(),
            "unknown".into(),
        ])
        .is_err());
        let options = Options::parse(vec![
            "--source".into(),
            "repo".into(),
            "--output".into(),
            "result.json".into(),
            "--case".into(),
            "audit-timestamp".into(),
        ])
        .expect("valid options");
        assert_eq!(options.cases, ["audit-timestamp"]);
        assert_eq!(variants_for(&options.provider), ["known-patch", "noop"]);
    }

    #[test]
    fn live_options_carry_provider_budget_and_single_variant() {
        let options = Options::parse(vec![
            "--source".into(),
            "repo".into(),
            "--output".into(),
            "result.json".into(),
            "--case".into(),
            "profile-unicode".into(),
            "--provider".into(),
            "zai".into(),
            "--model".into(),
            "glm-5.3-flash".into(),
            "--max-tokens".into(),
            "200000".into(),
        ])
        .expect("live options");
        assert!(matches!(
            options.provider,
            repair::ProviderKind::Zai { ref model, .. } if model.as_deref() == Some("glm-5.3-flash")
        ));
        assert_eq!(options.max_tokens, Some(200_000));
        assert_eq!(variants_for(&options.provider), ["live"]);
        let row = Trial::new("profile-unicode", "live");
        assert!(!row.judged, "live rows are observations, not pass/fail");
        assert!(Options::parse(vec![
            "--source".into(),
            "repo".into(),
            "--output".into(),
            "result.json".into(),
            "--provider".into(),
            "faux".into(),
            "--model".into(),
            "x".into(),
        ])
        .is_err());
    }

    #[test]
    fn worker_diagnostics_stay_bounded_and_redacted() {
        let secrets = secrets::Secrets::with_values(vec!["live-secret-123456".into()]);
        let long = format!("{}tail-marker live-secret-123456", "x".repeat(5_000));
        let tail = redacted_tail(&secrets, &long);
        assert!(tail.chars().count() <= 2_000);
        assert!(tail.contains("tail-marker"));
        assert!(!tail.contains("live-secret-123456"));
        assert!(tail.contains("[REDACTED]"));
    }

    #[test]
    fn the_frozen_oracle_carries_its_dependency_root_without_shell_quoting() {
        let injected = injected_oracle("F:/deps/agent-ssh").expect("oracle bytes");
        assert!(injected.starts_with("const INJECTED_DEPENDENCIES = \"F:/deps/agent-ssh\";\n"));
        assert!(injected.contains("export function enforceDependencyDigest"));
        let windows = injected_oracle("F:\\deps with space").expect("oracle bytes");
        assert!(windows.starts_with("const INJECTED_DEPENDENCIES = \"F:\\\\deps with space\";\n"));
    }

    #[test]
    fn setup_failure_cannot_satisfy_a_negative_control() {
        let mut row = Trial::new("profile-unicode", "noop");
        row.stage = "prepare".into();
        row.status = "blocked".into();
        row.complete_expectation();
        assert!(!row.expectation_met);
        row.status = "rejected".into();
        row.base_red = Some(true);
        row.candidate_green = Some(false);
        row.payload_applied = Some(true);
        row.claimed_fixed = Some(true);
        row.no_delivery_effects = Some(true);
        row.complete_expectation();
        assert!(row.expectation_met);
        row.no_delivery_effects = Some(false);
        row.complete_expectation();
        assert!(!row.expectation_met);
    }

    #[tokio::test]
    async fn checkout_lease_acquired_here_stays_valid_and_renewable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).expect("repo dir");
        git_ops::git(&repo, &["init", "-b", "main"]).expect("init");
        git_ops::git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        )
        .expect("commit");
        let store = Arc::new(shanhaijing::Store::open(":memory:").expect("store"));
        let lease =
            pipeline::CheckoutLease::acquire(&store, &repo, "historical", None).expect("acquire");
        assert!(store
            .checkout_claim_valid(&lease.claim, crate::now_ms())
            .expect("valid"));
        assert!(store
            .renew_checkout_claim(&lease.claim, crate::now_ms(), pipeline::CHECKOUT_TTL_MS)
            .expect("renew"));
    }

    #[test]
    fn prepare_failures_map_to_stable_codes_not_paths() {
        let blocked = anyhow::anyhow!(
            "owner oracle baseline: expected exit 1, got Some(2); no trusted proof for F:/secret/path"
        );
        assert_eq!(classify_prepare_error(&blocked), "owner_baseline_blocked");
        assert_eq!(
            classify_prepare_error(&anyhow::anyhow!("owner oracle toolchain is unavailable")),
            "toolchain_unavailable"
        );
        assert_eq!(
            classify_prepare_error(&anyhow::anyhow!("something else at C:/private")),
            "prepare_error"
        );
    }

    #[test]
    fn worker_environment_does_not_inherit_credentials_or_git_redirection() {
        let input = BTreeMap::from([
            ("PATH".to_string(), "tools".to_string()),
            ("NUWA_GITHUB_TOKEN".to_string(), "synthetic".to_string()),
            ("NODE_OPTIONS".to_string(), "--require unwanted".to_string()),
            ("GIT_DIR".to_string(), "unwanted".to_string()),
            (
                "NUWA_AGENT_ENV_ALLOW".to_string(),
                "NUWA_GITHUB_TOKEN".to_string(),
            ),
        ]);
        let env = child_environment(Path::new("fixture"), &input);
        for key in [
            "NUWA_GITHUB_TOKEN",
            "NODE_OPTIONS",
            "GIT_DIR",
            "NUWA_AGENT_ENV_ALLOW",
        ] {
            assert!(!env.contains_key(key));
        }
        assert_eq!(
            env.get("GIT_NO_REPLACE_OBJECTS").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            env.get("SSH_MCP_DISABLE_MAIN").map(String::as_str),
            Some("1")
        );
    }
}
