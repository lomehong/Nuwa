//! 发布关联：观察到的 release 与 merged 修复提交的祖先关系判定。
//!
//! 只读判定，不写库；Store 的状态机通过 `ReleaseRelation` 接收结果。
//! HTTP ingest 不做网络判定；仅 owner-attested ingest 与 serve 周期对账调用。

use std::path::Path;
use std::time::Duration;

use shanhaijing::ReleaseRelation;

const COMPARE_TIMEOUT: Duration = Duration::from_secs(30);

pub fn valid_hex40(value: &str) -> bool {
    value.len() == 40 && value.chars().all(|c| c.is_ascii_hexdigit())
}

fn valid_slug(slug: &str) -> bool {
    let mut parts = slug.split('/');
    matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None)
        if !a.is_empty() && !b.is_empty()
            && a.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && b.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
}

/// GitHub compare：`base=release, head=fix`。behind/identical 表示修复已是
/// release 的祖先（含修复）；ahead/diverged 表示不含；其它一律 Unknown。
pub async fn relation_via_api(
    slug: &str,
    fix_sha: &str,
    release_sha: &str,
    token: &str,
    base_url: &str,
) -> ReleaseRelation {
    if !valid_slug(slug) || !valid_hex40(fix_sha) || !valid_hex40(release_sha) {
        return ReleaseRelation::Unknown;
    }
    let client = match github_client() {
        Ok(client) => client,
        Err(_) => return ReleaseRelation::Unknown,
    };
    let url = format!(
        "{}/repos/{slug}/compare/{release_sha}...{fix_sha}",
        base_url.trim_end_matches('/')
    );
    let call = client
        .get(url)
        .bearer_auth(token)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "nuwa")
        .timeout(COMPARE_TIMEOUT)
        .send();
    let response = match call.await {
        Ok(response) => response,
        Err(_) => return ReleaseRelation::Unknown,
    };
    if !response.status().is_success() {
        return ReleaseRelation::Unknown;
    }
    let payload: serde_json::Value = match response.json().await {
        Ok(payload) => payload,
        Err(_) => return ReleaseRelation::Unknown,
    };
    match payload["status"].as_str() {
        Some("behind" | "identical") => ReleaseRelation::Included,
        Some("ahead" | "diverged") => ReleaseRelation::NotIncluded,
        _ => ReleaseRelation::Unknown,
    }
}

fn github_client() -> anyhow::Result<reqwest::Client> {
    crate::ci::github_http_client()
}

/// 本地 git 判定：两对象都可达时才回答；对象缺失/命令失败返回 None（交 API 兜底）。
pub async fn relation_with_checkout(
    repo: &Path,
    fix_sha: &str,
    release_sha: &str,
) -> Option<ReleaseRelation> {
    if !valid_hex40(fix_sha) || !valid_hex40(release_sha) {
        return None;
    }
    for sha in [fix_sha, release_sha] {
        let probe = format!("{sha}^{{commit}}");
        let out = crate::git_ops::run_process(
            "git",
            &["cat-file", "-e", probe.as_str()],
            repo,
            Duration::from_secs(5),
            None,
        )
        .await
        .ok()?;
        if !out.success || out.timed_out {
            return None;
        }
    }
    let out = crate::git_ops::run_process(
        "git",
        &["merge-base", "--is-ancestor", fix_sha, release_sha],
        repo,
        Duration::from_secs(5),
        None,
    )
    .await
    .ok()?;
    match (out.success, out.exit_code) {
        (true, Some(0)) => Some(ReleaseRelation::Included),
        (false, Some(1)) => Some(ReleaseRelation::NotIncluded),
        _ => None,
    }
}

// ---- 恢复对账（serve 周期；只读观测 + 事件证据） ----

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvActivity {
    pub fingerprint: String,
    pub release_sha: String,
    pub observed_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryVerdict {
    /// 窗口内无可信活动：不判定。
    Undecided,
    /// 有部署证据但窗口未满或存在 unknown：仅观察。
    Observing {
        deployed: Vec<(String, String, i64)>,
    },
    /// 某些环境的最新 release 可证不含修复。
    NotReady {
        not_deployed: Vec<(String, String)>,
        deployed: Vec<(String, String, i64)>,
    },
    /// 全部活跃环境已部署且窗口满足：恢复。
    Recovered {
        window_days: i64,
        envs: Vec<(String, String, i64)>,
    },
}

/// 纯判定：per_env 是各环境窗口内最新的可信发布活动，relations 是已解析的
/// (env -> relation)。merged 不变量保证本指纹在窗口内无可信复发（否则已回弹），
/// 因此“窗口内每 env 有活动”即观测机会成立。
pub(crate) fn recovery_verdict(
    merged_at: i64,
    now: i64,
    window_days: i64,
    per_env: &BTreeMap<String, EnvActivity>,
    relations: &BTreeMap<String, ReleaseRelation>,
) -> RecoveryVerdict {
    if per_env.is_empty() {
        return RecoveryVerdict::Undecided;
    }
    let mut deployed = Vec::new();
    let mut not_deployed = Vec::new();
    let mut unknown = false;
    for (env, act) in per_env {
        match relations.get(env).copied().unwrap_or_default() {
            ReleaseRelation::Included => {
                deployed.push((env.clone(), act.release_sha.clone(), act.observed_at_ms))
            }
            ReleaseRelation::NotIncluded => {
                not_deployed.push((env.clone(), act.release_sha.clone()))
            }
            ReleaseRelation::Unknown => unknown = true,
        }
    }
    if !not_deployed.is_empty() {
        return RecoveryVerdict::NotReady {
            not_deployed,
            deployed,
        };
    }
    if deployed.is_empty() {
        return RecoveryVerdict::Undecided;
    }
    if unknown || now.saturating_sub(merged_at) < window_days.max(1) * 86_400_000 {
        return RecoveryVerdict::Observing { deployed };
    }
    RecoveryVerdict::Recovered {
        window_days,
        envs: deployed,
    }
}

type RelationCache = Mutex<
    std::collections::HashMap<(String, String, String), (ReleaseRelation, std::time::Instant)>,
>;

fn relation_cache() -> &'static RelationCache {
    static CACHE: OnceLock<RelationCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

async fn resolve_relation(
    checkouts: &[std::path::PathBuf],
    slug: &str,
    fix: &str,
    release: &str,
    token: &str,
) -> ReleaseRelation {
    for path in checkouts {
        if let Some(relation) = relation_with_checkout(path, fix, release).await {
            return relation;
        }
    }
    let key = (slug.to_string(), fix.to_string(), release.to_string());
    {
        let cache = relation_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((relation, at)) = cache.get(&key) {
            if at.elapsed() < Duration::from_secs(3600) {
                return *relation;
            }
        }
    }
    let relation = relation_via_api(slug, fix, release, token, "https://api.github.com").await;
    relation_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, (relation, std::time::Instant::now()));
    relation
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// serve 周期对账：merged 问题单的部署/恢复事件证据。幂等（同 detail 不重复写）。
pub async fn reconcile(
    store: &std::sync::Arc<shanhaijing::Store>,
    token: &str,
    now: i64,
    window_days: i64,
) -> anyhow::Result<Vec<String>> {
    let window_ms = window_days.max(1) * 86_400_000;
    let since = now - window_ms;
    let mut lines = Vec::new();
    let runners = store.list_runners().map_err(|e| anyhow::anyhow!(e))?;
    for (fp, repo, fix, merged_at) in store.merged_operations().map_err(|e| anyhow::anyhow!(e))? {
        let activity = store
            .trusted_release_activity(&repo, since)
            .map_err(|e| anyhow::anyhow!(e))?;
        let mut per_env: BTreeMap<String, EnvActivity> = BTreeMap::new();
        for (act_fp, env, release, at) in activity {
            let Some(release) = release else { continue };
            per_env
                .entry(env.unwrap_or_else(|| "unknown".into()))
                .or_insert(EnvActivity {
                    fingerprint: act_fp,
                    release_sha: release,
                    observed_at_ms: at,
                });
        }
        if per_env.is_empty() {
            continue;
        }
        let checkouts: Vec<std::path::PathBuf> = runners
            .iter()
            .filter(|runner| runner.repo == repo)
            .filter_map(|runner| runner.repo_path.as_deref())
            .map(std::path::PathBuf::from)
            .collect();
        let mut relations = BTreeMap::new();
        for (env, act) in &per_env {
            let relation = resolve_relation(&checkouts, &repo, &fix, &act.release_sha, token).await;
            relations.insert(env.clone(), relation);
        }
        let verdict = recovery_verdict(merged_at, now, window_days, &per_env, &relations);
        let existing = store.events_for(&fp, 200).map_err(|e| anyhow::anyhow!(e))?;
        let already = |kind: &str, detail: &str| {
            existing
                .iter()
                .any(|event| event.kind == kind && event.detail == detail)
        };
        let mut emit = |kind: &str, detail: &str| -> anyhow::Result<()> {
            if already(kind, detail) {
                return Ok(());
            }
            store
                .record_event(&fp, now, Some(&repo), "system", kind, detail)
                .map_err(|e| anyhow::anyhow!(e))?;
            lines.push(format!("{kind} : {fp} — {detail}"));
            Ok(())
        };
        match verdict {
            RecoveryVerdict::Undecided => {}
            RecoveryVerdict::NotReady {
                not_deployed,
                deployed,
            } => {
                for (env, release) in &not_deployed {
                    emit(
                        "deployment",
                        &format!("fix_not_deployed env={env} release={release} fix={fix}"),
                    )?;
                }
                for (env, release, _) in &deployed {
                    emit(
                        "deployment",
                        &format!("fix_deployed env={env} release={release} fix={fix}"),
                    )?;
                }
            }
            RecoveryVerdict::Observing { deployed } => {
                for (env, release, _) in &deployed {
                    emit(
                        "deployment",
                        &format!("fix_deployed env={env} release={release} fix={fix}"),
                    )?;
                }
            }
            RecoveryVerdict::Recovered { window_days, envs } => {
                let envs_txt = envs
                    .iter()
                    .map(|(env, release, at)| format!("{env}:{release}@{at}"))
                    .collect::<Vec<_>>()
                    .join(",");
                let base = format!("recovered window={window_days}d envs={envs_txt} fix={fix}");
                let digest = sha256_hex(base.as_bytes());
                emit("recovery", &format!("{base} sha256={digest}"))?;
            }
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Json, Router};

    fn fix() -> String {
        "f".repeat(40)
    }

    fn release() -> String {
        "a".repeat(40)
    }

    async fn compare_server(status: &'static str) -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new().route(
            "/repos/acme/app/compare/{range}",
            get(move || {
                let status = status;
                async move { Json(serde_json::json!({ "status": status })) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn compare_status_maps_to_relation() {
        for (status, expected) in [
            ("behind", ReleaseRelation::Included),
            ("identical", ReleaseRelation::Included),
            ("ahead", ReleaseRelation::NotIncluded),
            ("diverged", ReleaseRelation::NotIncluded),
        ] {
            let (base, handle) = compare_server(status).await;
            let got = relation_via_api("acme/app", &fix(), &release(), "token", &base).await;
            handle.abort();
            assert_eq!(got, expected, "{status}");
        }
    }

    #[tokio::test]
    async fn malformed_inputs_never_call_the_api() {
        for (slug, fix_sha, release_sha) in [
            ("acme", fix(), release()),
            ("acme/app/extra", fix(), release()),
            ("acme/app", "xyz".to_string(), release()),
            ("acme/app", fix(), "a".repeat(39)),
            ("acme app", fix(), release()),
        ] {
            let got =
                relation_via_api(slug, &fix_sha, &release_sha, "token", "http://127.0.0.1:1").await;
            assert_eq!(got, ReleaseRelation::Unknown, "{slug}");
        }
    }

    #[tokio::test]
    async fn unreachable_server_is_unknown() {
        let got = relation_via_api(
            "acme/app",
            &fix(),
            &release(),
            "token",
            "http://127.0.0.1:1",
        )
        .await;
        assert_eq!(got, ReleaseRelation::Unknown);
    }

    #[tokio::test]
    async fn checkout_ancestry_uses_merge_base() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(repo)
                .output()
                .expect("git");
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "t"]);
        git(&["config", "user.email", "t@example.com"]);
        std::fs::write(repo.join("a.txt"), "a\n").expect("write");
        git(&["add", "."]);
        git(&["commit", "-m", "a"]);
        let first = git(&["rev-parse", "HEAD"]);
        std::fs::write(repo.join("b.txt"), "b\n").expect("write");
        git(&["add", "."]);
        git(&["commit", "-m", "b"]);
        let second = git(&["rev-parse", "HEAD"]);

        assert_eq!(
            relation_with_checkout(repo, &first, &second).await,
            Some(ReleaseRelation::Included)
        );
        assert_eq!(
            relation_with_checkout(repo, &second, &first).await,
            Some(ReleaseRelation::NotIncluded)
        );
        assert_eq!(
            relation_with_checkout(repo, &"9".repeat(40), &second).await,
            None
        );
    }

    fn activity(release: &str, at: i64) -> EnvActivity {
        EnvActivity {
            fingerprint: "fp".into(),
            release_sha: release.into(),
            observed_at_ms: at,
        }
    }

    #[test]
    fn recovery_verdict_matrix() {
        let new_release = "b".repeat(40);
        let day = 86_400_000i64;
        let mut per_env = BTreeMap::new();
        per_env.insert("prod".to_string(), activity(&new_release, 8 * day));
        let mut relations = BTreeMap::new();
        relations.insert("prod".to_string(), ReleaseRelation::Included);
        assert!(matches!(
            recovery_verdict(0, 8 * day, 7, &per_env, &relations),
            RecoveryVerdict::Recovered { window_days: 7, .. }
        ));
        assert!(matches!(
            recovery_verdict(0, 6 * day, 7, &per_env, &relations),
            RecoveryVerdict::Observing { .. }
        ));
        relations.insert("prod".to_string(), ReleaseRelation::NotIncluded);
        assert!(matches!(
            recovery_verdict(0, 8 * day, 7, &per_env, &relations),
            RecoveryVerdict::NotReady { .. }
        ));
        relations.insert("prod".to_string(), ReleaseRelation::Unknown);
        assert!(matches!(
            recovery_verdict(0, 8 * day, 7, &per_env, &relations),
            RecoveryVerdict::Undecided
        ));
        // 混合：prod 已部署、staging unknown → 只观察，不宣称恢复。
        let mut mixed = per_env.clone();
        mixed.insert("staging".to_string(), activity(&new_release, 8 * day));
        let mut mixed_rel = BTreeMap::new();
        mixed_rel.insert("prod".to_string(), ReleaseRelation::Included);
        mixed_rel.insert("staging".to_string(), ReleaseRelation::Unknown);
        assert!(matches!(
            recovery_verdict(0, 8 * day, 7, &mixed, &mixed_rel),
            RecoveryVerdict::Observing { deployed } if deployed.len() == 1
        ));
        assert!(matches!(
            recovery_verdict(0, 8 * day, 7, &BTreeMap::new(), &BTreeMap::new()),
            RecoveryVerdict::Undecided
        ));
    }
}
