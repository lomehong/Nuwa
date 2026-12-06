pub mod actions;
pub mod auth;
pub mod benchmarks;
pub mod common;
pub mod events;
pub mod issues;
pub mod memory;
pub mod overview;
pub mod projects;
pub mod repos;
pub mod runners;
pub mod settings;
pub mod skills;
pub mod system;
pub mod transcript;
pub mod trends;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::serve::AppState;

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub fields: Option<BTreeMap<String, String>>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

#[derive(Serialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct ErrorDetail {
    #[cfg_attr(feature = "ts-export", ts(type = "string"))]
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, String>>,
}

impl From<ApiError> for ErrorBody {
    fn from(e: ApiError) -> Self {
        Self {
            error: ErrorDetail {
                code: e.code,
                message: e.message,
                fields: e.fields,
            },
        }
    }
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            fields: None,
        }
    }
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", message)
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }
    pub fn invalid_state(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "invalid_state", message)
    }
    /// Concurrent sync / conflicting actions (docs/09 §9.1).
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", message)
    }
    /// Non-systemd environments cannot schedule a restart (docs/09 §9.1).
    pub fn not_supported(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_IMPLEMENTED, "not_supported", message)
    }
    // Consumed by the issue endpoints in M2b/M2c.
    pub fn validation(fields: BTreeMap<String, String>) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: "validation_failed",
            message: "validation failed".into(),
            fields: Some(fields),
        }
    }
    pub fn rate_limited(retry_after_ms: i64) -> Self {
        Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            format!("retry after {retry_after_ms}ms"),
        )
    }
    // Consumed by the GitHub/LLM-backed endpoints in M2c.
    pub fn upstream(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "upstream_error", message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status;
        (status, Json(ErrorBody::from(self))).into_response()
    }
}

pub fn api_not_found() -> ApiError {
    ApiError::not_found("unknown API endpoint")
}

/// `/api/v1` router: public login plus session/CSRF-protected routes.
pub fn router(state: Arc<AppState>) -> axum::Router {
    use axum::routing::{get, patch, post, put};

    let public = axum::Router::new().route("/auth/login", post(auth::login));
    let protected = axum::Router::new()
        .route("/auth/logout", post(auth::logout))
        .route("/auth/me", get(auth::me))
        .route("/overview", get(overview::overview))
        .route("/projects", get(projects::projects))
        .route("/projects/{repo}/skills", get(skills::project_skills))
        .route("/projects/{repo}/memory", get(memory::list))
        .route(
            "/projects/{repo}/memory/{fp}",
            patch(memory::update).delete(memory::delete),
        )
        .route("/issues", get(issues::list))
        .route("/issues/{fp}", get(issues::detail))
        .route("/issues/{fp}/evidence", get(issues::evidence_index))
        .route(
            "/issues/{fp}/runs/{run_id}/evidence",
            get(issues::evidence_detail),
        )
        .route("/issues/{fp}/transcript", get(transcript::transcript))
        .route("/issues/{fp}/reopen", post(actions::reopen))
        .route("/issues/{fp}/ignore", post(actions::ignore))
        .route("/issues/{fp}/requeue", post(actions::requeue))
        .route("/runners", get(runners::list))
        .route("/runners/{id}/restart", post(actions::restart_runner))
        .route("/repos", get(repos::list).post(repos::create))
        .route("/repos/{repo}", put(repos::update).delete(repos::delete))
        .route("/sync", post(actions::sync))
        .route("/settings", get(settings::get).put(settings::put))
        .route("/settings/test", post(settings::test))
        .route("/settings/restart", post(settings::restart))
        .route("/system", get(system::system))
        .route("/events", get(events::list))
        .route("/metrics/trends", get(trends::trends))
        .route("/benchmarks", get(benchmarks::list))
        .route("/benchmarks/scenarios", get(benchmarks::scenarios))
        .route("/benchmarks/{id}", get(benchmarks::detail))
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            crate::session::require_session,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            crate::session::csrf_guard,
        ));
    public
        .merge(protected)
        .fallback(|| async { api_not_found() })
        .with_state((*state).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_serializes_shape() {
        let body = ErrorBody::from(ApiError::not_found("issue not found"));
        let value = serde_json::to_value(body).expect("json");
        assert_eq!(value["error"]["code"], "not_found");
        assert_eq!(value["error"]["message"], "issue not found");
    }
}
