//! 路由与接口处理。

use crate::auth::{authorize, AuthOutcome, AuthorizeParams};
use crate::security::{check_host, cors, require_token, HostPolicy, RequestOrigin};
use crate::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use prt_print::{PrintError, Printer};
use serde_json::json;
use std::sync::Arc;

/// 统一的错误响应：`{"error":"<代码>","message":"<中文说明>"}`。
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub fn bad_origin() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "bad_origin",
            "请求缺少合法的来源（Origin），只接受 http 或 https 网页发起的请求",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({ "error": self.code, "message": self.message })),
        )
            .into_response()
    }
}

/// 组装全部路由。中间件由外到内：Host 校验 → 跨域 → （受保护接口的）令牌校验。
pub fn build(state: AppState, hosts: HostPolicy) -> Router {
    let protected = Router::new()
        .route("/v1/printers", get(printers))
        .route_layer(from_fn_with_state(state.clone(), require_token));
    Router::new()
        .route("/v1/ping", get(ping))
        .route("/v1/auth/request", post(auth_request))
        .merge(protected)
        .layer(from_fn_with_state(state.clone(), cors))
        .layer(from_fn_with_state(Arc::new(hosts), check_host))
        .with_state(state)
}

async fn ping() -> Json<serde_json::Value> {
    Json(json!({ "name": "prt4web", "version": env!("CARGO_PKG_VERSION") }))
}

async fn auth_request(
    State(state): State<AppState>,
    RequestOrigin(origin): RequestOrigin,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !state.deps.allowlist.contains(&origin) {
        let params = AuthorizeParams {
            authorizer: state.deps.authorizer.clone(),
            allowlist: state.deps.allowlist.clone(),
            pending: state.pending.clone(),
            timeout: state.auth_timeout,
            deny_cooldown: state.deny_cooldown,
        };
        let outcome = authorize(&origin, params).await;
        match outcome {
            AuthOutcome::Approved => {}
            AuthOutcome::Denied => {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "denied",
                    "用户拒绝了该网站的打印请求",
                ))
            }
            AuthOutcome::TimedOut => {
                return Err(ApiError::new(
                    StatusCode::REQUEST_TIMEOUT,
                    "timeout",
                    "等待用户确认超时，请重试",
                ))
            }
            AuthOutcome::Busy => {
                return Err(ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "busy",
                    "等待确认的网站太多，请稍后再试",
                ))
            }
            AuthOutcome::Failed => {
                return Err(ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "auth_failed",
                    "询问用户时出错，请重试",
                ))
            }
        }
    }
    let token = state.tokens.issue(&origin);
    Ok(Json(json!({ "token": token })))
}

async fn printers(State(state): State<AppState>) -> Result<Json<Vec<Printer>>, ApiError> {
    let backend = state.deps.backend.clone();
    let result = tokio::task::spawn_blocking(move || backend.list_printers())
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "读取打印机列表时出错",
            )
        })?;
    result.map(Json).map_err(print_error)
}

pub fn print_error(e: PrintError) -> ApiError {
    let (status, code) = match e {
        PrintError::Unsupported => (StatusCode::NOT_IMPLEMENTED, "unsupported"),
        PrintError::NoPrinter => (StatusCode::NOT_FOUND, "no_printer"),
        PrintError::PrinterNotFound(_) => (StatusCode::NOT_FOUND, "printer_not_found"),
        PrintError::Spooler(_) | PrintError::Io(_) => {
            (StatusCode::INTERNAL_SERVER_ERROR, "printer_error")
        }
    };
    ApiError::new(status, code, e.to_string())
}
