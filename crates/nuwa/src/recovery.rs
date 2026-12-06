//! Owner-initiated recovery for unfinished deliveries.
//!
//! An unfinished delivery blocks the whole repo from claiming new work until it
//! is reconciled. Automatic reconciliation retries every loop, but an
//! inconclusive GitHub lookup can keep a repo halted indefinitely. This command
//! lets the owner attest that they reviewed the evidence and ask for an
//! immediate reconciliation now. Attestation never weakens the evidence rules:
//! adoption requires an open PR at the exact verified head/base, and release
//! requires a definitive "no PR" plus a successful conditional remote cleanup.

use anyhow::Context;

use crate::{deliver, git_ops, pipeline, secrets, trace};

/// A recorded transition happens only when the blocking signature changes;
/// recording one decision event per poll would flood the timeline.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BlockTransition {
    Blocked(String),
    Resumed,
}

fn block_transition(previous: Option<&str>, signature: Option<&str>) -> Option<BlockTransition> {
    if previous == signature {
        return None;
    }
    Some(match signature {
        Some(value) => BlockTransition::Blocked(value.to_string()),
        None => BlockTransition::Resumed,
    })
}

/// One transition event per blocking change for the whole process, keyed by
/// repo so pool workers share a single timeline entry.
pub(crate) fn note_block(
    store: &shanhaijing::Store,
    repo: &str,
    signature: Option<String>,
    fingerprint: &str,
) {
    use std::collections::BTreeMap;
    use std::sync::{Mutex, OnceLock};
    static SIGNALS: OnceLock<Mutex<BTreeMap<String, String>>> = OnceLock::new();
    let change = {
        let mut signals = SIGNALS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = signals.get(repo).cloned();
        let Some(change) = block_transition(previous.as_deref(), signature.as_deref()) else {
            return;
        };
        match &signature {
            Some(value) => {
                signals.insert(repo.to_string(), value.clone());
            }
            None => {
                signals.remove(repo);
            }
        }
        change
    };
    let (decision, reason) = match &change {
        BlockTransition::Blocked(value) => ("blocked", value.clone()),
        BlockTransition::Resumed => ("resumed", "blockers cleared".to_string()),
    };
    trace::record(
        store,
        fingerprint,
        repo,
        trace::Decision {
            stage: "recovery",
            decision,
            reason: &reason,
            details: serde_json::json!({ "block": reason }),
        },
    );
}

pub(crate) enum Attestation {
    /// Owner reviewed the branch/head and expects no PR to exist.
    Absent,
    /// Owner attests a specific PR URL exists for the verified head.
    Pr { url: String },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RecoveryOutcome {
    Adopted { pr_url: String },
    ReleasedNoPr,
    Refused { reason: &'static str },
}

impl RecoveryOutcome {
    fn line(&self) -> &'static str {
        match self {
            Self::Adopted { .. } => "adopted",
            Self::ReleasedNoPr => "released",
            Self::Refused { reason } => reason,
        }
    }
}

/// Release the claim only while it is still ours; every reconcile outcome that
/// keeps the delivery pending leaves evidence for the next owner.
struct ClaimGuard<'a> {
    store: &'a shanhaijing::Store,
    claim: shanhaijing::DeliveryClaim,
}

impl Drop for ClaimGuard<'_> {
    fn drop(&mut self) {
        if crate::deliver::ensure_delivery_owned(self.store, &self.claim).is_ok() {
            let _ = self
                .store
                .release_delivery_claim(&self.claim, crate::now_ms());
        }
    }
}

/// Reconcile one claimed delivery against a precomputed GitHub lookup.
///
/// Attestation authorizes running now and records the owner's review; it never
/// replaces evidence. Adoption needs an open PR at the exact verified head and
/// base; release needs a definitive absence and a successful conditional
/// cleanup. Anything else is refused and leaves every piece of evidence.
pub(crate) async fn attest_recovery<D, F>(
    store: &shanhaijing::Store,
    claim: shanhaijing::DeliveryClaim,
    precheck: anyhow::Result<Option<crate::deliver::RecoveredPullRequest>>,
    attestation: &Attestation,
    slug: &str,
    max_attempts: u64,
    delete: D,
) -> RecoveryOutcome
where
    D: FnOnce() -> F,
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    let guard = ClaimGuard { store, claim };
    let claim = &guard.claim;
    let delivery = &claim.delivery;
    let attested_url = match attestation {
        Attestation::Absent => None,
        Attestation::Pr { url } => Some(url.as_str()),
    };
    let prefetched = match precheck {
        Ok(found) => found,
        Err(_) => {
            return RecoveryOutcome::Refused {
                reason: "github_lookup_failed",
            }
        }
    };
    enum Plan {
        Release,
        Adopt(crate::deliver::RecoveredPullRequest),
    }
    let plan = match (attested_url, prefetched) {
        (None, None) => Plan::Release,
        (None, Some(pr)) if pr.matches(&delivery.head_sha, &delivery.base) => Plan::Adopt(pr),
        (None, Some(_)) => {
            return RecoveryOutcome::Refused {
                reason: "pr_head_base_mismatch",
            }
        }
        (Some(_), None) => {
            return RecoveryOutcome::Refused {
                reason: "no_pr_at_attested_head",
            }
        }
        (Some(_), Some(pr)) if !pr.matches(&delivery.head_sha, &delivery.base) => {
            return RecoveryOutcome::Refused {
                reason: "pr_head_base_mismatch",
            };
        }
        (Some(url), Some(pr)) if pr.url != url => {
            return RecoveryOutcome::Refused {
                reason: "attested_url_mismatch",
            };
        }
        (Some(_), Some(pr)) => Plan::Adopt(pr),
    };
    let (lookup, adopted_url) = match plan {
        Plan::Release => (None, None),
        Plan::Adopt(pr) => {
            let url = pr.url.clone();
            (Some(pr), Some(url))
        }
    };
    let reconciled = crate::reconcile_delivery_claim(
        store,
        claim,
        slug,
        max_attempts,
        async move { Ok(lookup) },
        delete,
    )
    .await;
    match (reconciled, adopted_url) {
        (Ok(true), Some(pr_url)) => RecoveryOutcome::Adopted { pr_url },
        (Ok(true), None) => RecoveryOutcome::ReleasedNoPr,
        _ => RecoveryOutcome::Refused {
            reason: "reconciliation_inconclusive",
        },
    }
}

/// Repository identity used as the deliveries key: the instruction file's
/// `repo` field, exactly like the runner's claim filter.
pub(crate) fn repo_identity(repo: &std::path::Path) -> anyhow::Result<String> {
    let path = repo.join("nuwa.repo.json");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text).context("parse nuwa.repo.json")?;
    value
        .get("repo")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|repo| !repo.is_empty())
        .map(str::to_string)
        .context("nuwa.repo.json has no repo identity")
}

fn branch_listing(repo: &std::path::Path) -> Vec<(String, String)> {
    // Read-only view of the retained agent branches; failure is not fatal.
    git_ops::git(
        repo,
        &[
            "for-each-ref",
            "refs/heads/agent/fix",
            "--format=%(refname:short) %(objectname)",
        ],
    )
    .unwrap_or_default()
    .lines()
    .filter_map(|line| {
        let (name, sha) = line.split_once(' ')?;
        Some((name.to_string(), sha.to_string()))
    })
    .collect()
}

fn print_list(
    identity: &str,
    pending: &[shanhaijing::DeliveryRow],
    branches: &[(String, String)],
    json: bool,
) {
    if json {
        let payload = serde_json::json!({
            "repo": identity,
            "pending": pending.iter().map(|row| serde_json::json!({
                "id": row.id,
                "state": row.state.as_str(),
                "branch": row.branch,
                "head_sha": row.head_sha,
                "base": row.base,
                "created_at_ms": row.created_at,
                "updated_at_ms": row.updated_at,
                "pr_url": row.pr_url,
                "detail": row.detail,
            })).collect::<Vec<_>>(),
            "branches": branches.iter().map(|(name, sha)| serde_json::json!({
                "name": name, "tip": sha,
            })).collect::<Vec<_>>(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
        return;
    }
    if pending.is_empty() {
        println!("pending    : none — the repo is not blocked");
    }
    let now = crate::now_ms();
    for row in pending {
        let age_hours = (now - row.created_at).max(0) / 3_600_000;
        println!(
            "pending    : {} state={} age={}h branch={} head={} base={} pr={}",
            row.id,
            row.state.as_str(),
            age_hours,
            row.branch,
            &row.head_sha[..12.min(row.head_sha.len())],
            row.base,
            row.pr_url.as_deref().unwrap_or("-"),
        );
        if let Some(detail) = &row.detail {
            println!("             {detail}");
        }
    }
    for (name, sha) in branches {
        println!("branch     : {name} tip={}", &sha[..12.min(sha.len())]);
    }
}

struct Options {
    db: std::path::PathBuf,
    repo: std::path::PathBuf,
    repo_id: Option<String>,
    push: bool,
    list_mode: bool,
    json: bool,
    delivery: Option<String>,
    attestation: Option<Attestation>,
    reason: Option<String>,
}

fn parse_options(args: Vec<String>) -> anyhow::Result<Options> {
    let mut db = std::path::PathBuf::from("shanhaijing.db");
    let mut repo = None;
    let mut repo_id = None;
    let mut push = false;
    let mut list_mode = false;
    let mut json = false;
    let mut delivery = None;
    let mut absent = false;
    let mut pr = None;
    let mut reason = None;
    let mut it = args.into_iter();
    while let Some(flag) = it.next() {
        let mut value = |name: &str| it.next().with_context(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--db" => db = std::path::PathBuf::from(value("--db")?),
            "--repo" => repo = Some(std::path::PathBuf::from(value("--repo")?)),
            "--repo-id" => repo_id = Some(value("--repo-id")?),
            "--push" => push = true,
            "--list" => list_mode = true,
            "--json" => json = true,
            "--delivery" => delivery = Some(value("--delivery")?),
            "--attest-absent" => absent = true,
            "--attest-pr" => pr = Some(value("--attest-pr")?),
            "--reason" => reason = Some(value("--reason")?),
            other => anyhow::bail!("unknown recover flag {other}"),
        }
    }
    let attestation = match (absent, pr) {
        (true, None) => Some(Attestation::Absent),
        (false, Some(url)) => Some(Attestation::Pr { url }),
        (false, None) => None,
        (true, Some(_)) => anyhow::bail!("choose exactly one of --attest-absent / --attest-pr"),
    };
    anyhow::ensure!(
        list_mode ^ delivery.is_some(),
        "choose either --list or --delivery <id>"
    );
    anyhow::ensure!(
        list_mode || attestation.is_some(),
        "--delivery requires --attest-absent or --attest-pr <url>"
    );
    Ok(Options {
        db,
        repo: repo.context("--repo <checkout> is required")?,
        repo_id,
        push,
        list_mode,
        json,
        delivery,
        attestation,
        reason,
    })
}

/// `nuwa recover`: owner-initiated reconciliation of unfinished deliveries.
/// The CLI never widens the evidence rules; it only lets the owner trigger the
/// same conservative reconciliation immediately after reviewing the evidence.
pub(crate) async fn run(args: Vec<String>) -> anyhow::Result<()> {
    let options = parse_options(args)?;
    let repo = std::path::absolute(&options.repo)
        .with_context(|| format!("resolve {}", options.repo.display()))?;
    let store = shanhaijing::Store::open(&options.db)
        .with_context(|| format!("open db {}", options.db.display()))?;
    let identity = match options.repo_id {
        Some(identity) => identity,
        None => repo_identity(&repo)?,
    };
    let pending = store.pending_deliveries(&identity)?;
    if options.list_mode {
        print_list(&identity, &pending, &branch_listing(&repo), options.json);
        return Ok(());
    }
    let id = options.delivery.expect("validated");
    let attestation = options.attestation.expect("validated");
    anyhow::ensure!(
        pending.iter().any(|row| row.id == id),
        "delivery {id} is not pending for {identity}"
    );
    let secrets = secrets::Secrets::load();
    let token = secrets
        .github_token
        .clone()
        .context("NUWA_GITHUB_TOKEN is required to verify the remote state")?;
    let origin = git_ops::git(&repo, &["remote", "get-url", "origin"])?;
    let slug =
        deliver::parse_github_slug(&origin).context("parse GitHub owner/repo from origin")?;
    let now = crate::now_ms();
    let claim = store
        .claim_delivery_by_id(&identity, &id, "recover", now, pipeline::CHECKOUT_TTL_MS)?
        .with_context(|| format!("delivery {id} is claimed by another process; retry later"))?;
    let delivery = claim.delivery.clone();
    let precheck = deliver::find_pr_by_head(
        &token,
        &slug,
        &delivery.branch,
        &delivery.head_sha,
        &delivery.base,
    )
    .await;
    let branch = delivery.branch.clone();
    let head_sha = delivery.head_sha.clone();
    let repo_dir = repo.clone();
    let push = options.push;
    let outcome = attest_recovery(
        &store,
        claim,
        precheck,
        &attestation,
        &slug,
        delivery_max_attempts(),
        || async move {
            if !push {
                anyhow::bail!(
                    "remote cleanup disabled; rerun with --push once the orphan branch is reviewed"
                );
            }
            git_ops::delete_remote_branch_if_matches(
                &repo_dir,
                &branch,
                &head_sha,
                std::time::Duration::from_secs(60),
            )
            .await
        },
    )
    .await;
    let attestation_label = match &attestation {
        Attestation::Absent => "absent",
        Attestation::Pr { .. } => "pr",
    };
    trace::record(
        &store,
        &delivery.fingerprint,
        &identity,
        trace::Decision {
            stage: "recovery",
            decision: outcome.line(),
            reason: options
                .reason
                .as_deref()
                .unwrap_or("owner-attested recovery"),
            details: serde_json::json!({
                "delivery_id": delivery.id,
                "attestation": attestation_label,
                "pr_url": delivery.pr_url,
            }),
        },
    );
    match &outcome {
        RecoveryOutcome::Adopted { pr_url } => println!("adopted    : {id} — {pr_url}"),
        RecoveryOutcome::ReleasedNoPr => {
            println!(
                "released   : {id} — definitive no PR; branch cleanup verified where applicable"
            )
        }
        RecoveryOutcome::Refused { reason } => {
            anyhow::bail!("recovery refused: {reason}; all evidence retained")
        }
    }
    Ok(())
}

/// CI watch retries are independent of this value; it only feeds the adopted
/// watch's retry budget, matching the runner default when no config is read.
fn delivery_max_attempts() -> u64 {
    3
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deliver::RecoveredPullRequest;
    use shanhaijing::{DeliveryStart, DeliveryState, Store};

    const REPO: &str = "example.com/app";
    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    const BASE: &str = "main";
    const PR_URL: &str = "https://github.com/example/app/pull/7";

    fn claimed_delivery(store: &Store) -> shanhaijing::DeliveryClaim {
        let now = crate::now_ms();
        let start = DeliveryStart {
            id: "recover-delivery".into(),
            run_id: None,
            fingerprint: "fp-recover".into(),
            repo: REPO.into(),
            branch: "agent/fix/fp-recover".into(),
            base: BASE.into(),
            head_sha: HEAD.into(),
            now,
        };
        let seed = store
            .claim_delivery(&start, "seed", 60_000)
            .expect("seed")
            .expect("won");
        assert!(store.release_delivery_claim(&seed, now).expect("release"));
        store
            .claim_delivery_by_id(REPO, "recover-delivery", "recover", now, 60_000)
            .expect("claim")
            .expect("claimed")
    }

    fn pr(url: &str, head: &str, base: &str) -> RecoveredPullRequest {
        RecoveredPullRequest {
            url: url.into(),
            number: 7,
            head_sha: head.into(),
            base_ref: base.into(),
            created_at_ms: None,
        }
    }

    fn state_of(store: &Store, id: &str) -> Option<DeliveryState> {
        store
            .pending_deliveries(REPO)
            .expect("pending")
            .into_iter()
            .find(|row| row.id == id)
            .map(|row| row.state)
    }

    #[test]
    fn block_transition_reports_only_changes() {
        assert_eq!(block_transition(None, None), None, "idle stays silent");
        assert_eq!(
            block_transition(None, Some("delivery:d1")),
            Some(BlockTransition::Blocked("delivery:d1".into()))
        );
        assert_eq!(
            block_transition(Some("delivery:d1"), Some("delivery:d1")),
            None
        );
        assert_eq!(
            block_transition(Some("delivery:d1"), Some("branch:agent/fix/x")),
            Some(BlockTransition::Blocked("branch:agent/fix/x".into()))
        );
        assert_eq!(
            block_transition(Some("branch:agent/fix/x"), None),
            Some(BlockTransition::Resumed)
        );
        assert_eq!(
            block_transition(None, None),
            None,
            "repeated idle is silent"
        );
    }

    #[test]
    fn cli_requires_one_mode_and_matching_attestation() {
        let base = vec!["--repo".to_string(), "checkout".to_string()];
        assert!(parse_options(base.clone()).is_err(), "no mode is refused");
        let mut list = base.clone();
        list.push("--list".into());
        let parsed = parse_options(list).expect("list mode");
        assert!(parsed.list_mode && parsed.delivery.is_none());
        let mut both = base.clone();
        both.extend(["--list".into(), "--delivery".into(), "d".into()]);
        assert!(
            parse_options(both).is_err(),
            "list and delivery are exclusive"
        );
        let mut no_attest = base.clone();
        no_attest.extend(["--delivery".into(), "d".into()]);
        assert!(
            parse_options(no_attest).is_err(),
            "delivery needs attestation"
        );
        let mut conflicting = base.clone();
        conflicting.extend([
            "--delivery".into(),
            "d".into(),
            "--attest-absent".into(),
            "--attest-pr".into(),
            "https://example/pull/1".into(),
        ]);
        assert!(
            parse_options(conflicting).is_err(),
            "attestations are exclusive"
        );
        let mut absent = base;
        absent.extend([
            "--delivery".into(),
            "d".into(),
            "--attest-absent".into(),
            "--push".into(),
        ]);
        let parsed = parse_options(absent).expect("absent attestation");
        assert!(parsed.push);
        assert!(matches!(parsed.attestation, Some(Attestation::Absent)));
    }

    #[test]
    fn repo_identity_comes_from_the_instruction_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(
            repo_identity(dir.path()).is_err(),
            "missing file is refused"
        );
        std::fs::write(
            dir.path().join("nuwa.repo.json"),
            r#"{"repo":"  example.com/app  "}"#,
        )
        .expect("write");
        assert_eq!(
            repo_identity(dir.path()).expect("identity"),
            "example.com/app"
        );
        std::fs::write(dir.path().join("nuwa.repo.json"), r#"{}"#).expect("write");
        assert!(
            repo_identity(dir.path()).is_err(),
            "blank identity is refused"
        );
    }

    #[tokio::test]
    async fn absent_with_definitive_no_pr_and_clean_cleanup_releases_the_repo() {
        let store = Store::open(":memory:").expect("store");
        let claim = claimed_delivery(&store);
        let outcome = attest_recovery(
            &store,
            claim,
            Ok(None),
            &Attestation::Absent,
            "example/app",
            3,
            || async { Ok(()) },
        )
        .await;
        assert_eq!(outcome, RecoveryOutcome::ReleasedNoPr);
        assert!(store.pending_deliveries(REPO).expect("pending").is_empty());
    }

    #[tokio::test]
    async fn absent_keeps_evidence_when_cleanup_fails() {
        let store = Store::open(":memory:").expect("store");
        let claim = claimed_delivery(&store);
        let id = claim.delivery.id.clone();
        let outcome = attest_recovery(
            &store,
            claim,
            Ok(None),
            &Attestation::Absent,
            "example/app",
            3,
            || async { anyhow::bail!("refused") },
        )
        .await;
        assert_eq!(
            outcome,
            RecoveryOutcome::Refused {
                reason: "reconciliation_inconclusive"
            }
        );
        assert_eq!(state_of(&store, &id), Some(DeliveryState::Ambiguous));
    }

    #[tokio::test]
    async fn absent_adopts_a_pr_found_at_the_verified_head() {
        let store = Store::open(":memory:").expect("store");
        let claim = claimed_delivery(&store);
        let outcome = attest_recovery(
            &store,
            claim,
            Ok(Some(pr(PR_URL, HEAD, BASE))),
            &Attestation::Absent,
            "example/app",
            3,
            || async { anyhow::bail!("must not delete") },
        )
        .await;
        assert_eq!(
            outcome,
            RecoveryOutcome::Adopted {
                pr_url: PR_URL.into()
            }
        );
    }

    #[tokio::test]
    async fn absent_refuses_when_a_pr_exists_at_a_different_identity() {
        let store = Store::open(":memory:").expect("store");
        let claim = claimed_delivery(&store);
        let id = claim.delivery.id.clone();
        let outcome = attest_recovery(
            &store,
            claim,
            Ok(Some(pr(PR_URL, "ffff", BASE))),
            &Attestation::Absent,
            "example/app",
            3,
            || async { Ok(()) },
        )
        .await;
        assert_eq!(
            outcome,
            RecoveryOutcome::Refused {
                reason: "pr_head_base_mismatch"
            }
        );
        assert!(
            state_of(&store, &id).is_some(),
            "delivery evidence must stay pending"
        );
    }

    #[tokio::test]
    async fn absent_refuses_on_lookup_failure() {
        let store = Store::open(":memory:").expect("store");
        let claim = claimed_delivery(&store);
        let outcome = attest_recovery(
            &store,
            claim,
            Err(anyhow::anyhow!("offline")),
            &Attestation::Absent,
            "example/app",
            3,
            || async { Ok(()) },
        )
        .await;
        assert_eq!(
            outcome,
            RecoveryOutcome::Refused {
                reason: "github_lookup_failed"
            }
        );
    }

    #[tokio::test]
    async fn attested_url_adopts_only_that_exact_pr() {
        let store = Store::open(":memory:").expect("store");
        let claim = claimed_delivery(&store);
        let outcome = attest_recovery(
            &store,
            claim,
            Ok(Some(pr(PR_URL, HEAD, BASE))),
            &Attestation::Pr { url: PR_URL.into() },
            "example/app",
            3,
            || async { Ok(()) },
        )
        .await;
        assert_eq!(
            outcome,
            RecoveryOutcome::Adopted {
                pr_url: PR_URL.into()
            }
        );
    }

    #[tokio::test]
    async fn attested_url_mismatch_is_refused_not_adopted() {
        let store = Store::open(":memory:").expect("store");
        let claim = claimed_delivery(&store);
        let other = "https://github.com/example/app/pull/9";
        let outcome = attest_recovery(
            &store,
            claim,
            Ok(Some(pr(other, HEAD, BASE))),
            &Attestation::Pr { url: PR_URL.into() },
            "example/app",
            3,
            || async { Ok(()) },
        )
        .await;
        assert_eq!(
            outcome,
            RecoveryOutcome::Refused {
                reason: "attested_url_mismatch"
            }
        );
    }

    #[tokio::test]
    async fn attested_url_without_any_pr_is_refused() {
        let store = Store::open(":memory:").expect("store");
        let claim = claimed_delivery(&store);
        let outcome = attest_recovery(
            &store,
            claim,
            Ok(None),
            &Attestation::Pr { url: PR_URL.into() },
            "example/app",
            3,
            || async { Ok(()) },
        )
        .await;
        assert_eq!(
            outcome,
            RecoveryOutcome::Refused {
                reason: "no_pr_at_attested_head"
            }
        );
    }
}
