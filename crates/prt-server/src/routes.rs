//! 路由与接口处理。

use crate::auth::{authorize, AuthOutcome, AuthorizeParams};
use crate::jobs::{self, Job, PrintWork, RenderFailure};
use crate::security::{
    check_host, cors, require_token, AuthorizedOrigin, HostPolicy, RequestOrigin,
};
use crate::{ws, AppState};
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{header, StatusCode};
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use prt_core::Content;
use prt_print::{PrintError, Printer};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

/// 请求体上限（字节）。
pub const MAX_BODY_BYTES: usize = 20 * 1024 * 1024;
/// 打印份数的取值范围。
const COPIES: std::ops::RangeInclusive<u64> = 1..=999;

/// 统一的错误响应：`{"error":"<代码>","message":"<中文说明>"}`，
/// 校验失败时另带 `"path"` 指出出错的字段。
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub path: Option<String>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            path: None,
        }
    }

    /// `422 invalid`，`path` 指出出错的字段。
    pub fn invalid(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: Some(path.into()),
            ..Self::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid", message)
        }
    }

    pub fn bad_origin() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "bad_origin",
            "请求缺少合法的来源（Origin），只接受 http 或 https 网页发起的请求",
        )
    }

    pub fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "令牌无效或已失效，请重新申请授权",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.code, "message": self.message });
        if let Some(path) = self.path {
            body["path"] = json!(path);
        }
        (self.status, Json(body)).into_response()
    }
}

/// 组装全部路由。中间件由外到内：Host 校验 → 跨域 → （受保护接口的）令牌校验。
pub fn build(state: AppState, hosts: HostPolicy) -> Router {
    let protected = Router::new()
        .route("/v1/printers", get(printers))
        .route("/v1/preview", post(preview))
        .route("/v1/jobs", post(create_job))
        .route("/v1/jobs/{id}", get(get_job))
        .route_layer(from_fn_with_state(state.clone(), require_token));
    Router::new()
        .route("/v1/ping", get(ping))
        .route("/v1/auth/request", post(auth_request))
        // WebSocket 不能带 Authorization 头，令牌在查询参数里，由处理函数自己校验。
        .route("/v1/ws", get(ws::handler))
        .merge(protected)
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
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
    let listing = tokio::task::spawn_blocking(move || backend.list_printers());
    // 超时后放弃等待：卡住的阻塞线程无法取消，它稍后的结果被丢弃。
    let result = tokio::time::timeout(state.print_timeout, listing)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "timeout",
                format!(
                    "读取打印机列表超时：打印后端 {} 秒内没有响应",
                    state.print_timeout.as_secs_f32()
                ),
            )
        })?
        .map_err(|_| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "读取打印机列表时出错",
            )
        })?;
    result.map(Json).map_err(print_error)
}

async fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "没有这个接口")
}

async fn method_not_allowed() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "该接口不支持这种请求方法",
    )
}

#[derive(Deserialize)]
struct PreviewRequest {
    content: Content,
}

#[derive(Deserialize)]
struct JobRequest {
    content: Content,
    #[serde(default)]
    options: Option<JobOptions>,
}

#[derive(Deserialize, Default)]
struct JobOptions {
    #[serde(default)]
    printer: Option<String>,
    /// 先按任意 JSON 值读取，以便对非整数给出 422 而不是 400。
    #[serde(default)]
    copies: Option<serde_json::Value>,
}

/// 读取并解析 JSON 请求体：超过上限 413，读取或解析失败 400。
fn parse_json<T: DeserializeOwned>(body: Result<Bytes, BytesRejection>) -> Result<T, ApiError> {
    let body = body.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                format!("请求体不能超过 {} MB", MAX_BODY_BYTES / 1024 / 1024),
            )
        } else {
            ApiError::new(StatusCode::BAD_REQUEST, "bad_request", "读取请求体失败")
        }
    })?;
    serde_json::from_slice(&body).map_err(|e| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_request",
            format!("请求体不是合法的 JSON 或格式不对：{e}"),
        )
    })
}

fn check_content(content: &Content) -> Result<(), ApiError> {
    prt_core::validate(content).map_err(|e| ApiError::invalid(e.path, e.message))
}

fn parse_copies(copies: Option<serde_json::Value>) -> Result<u32, ApiError> {
    let Some(value) = copies.filter(|v| !v.is_null()) else {
        return Ok(1);
    };
    value
        .as_u64()
        .filter(|n| COPIES.contains(n))
        .map(|n| n as u32)
        .ok_or_else(|| {
            ApiError::invalid(
                "options.copies",
                format!(
                    "copies 必须是 {} 到 {} 之间的整数",
                    COPIES.start(),
                    COPIES.end()
                ),
            )
        })
}

async fn preview(
    State(state): State<AppState>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let PreviewRequest { content } = parse_json(body)?;
    check_content(&content)?;
    // 信号量从不关闭，acquire 不会失败。
    let _permit = state.previews.acquire().await.map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "生成预览时发生内部错误",
        )
    })?;
    let pdf = jobs::render(content, state.deps.html.clone(), state.render_timeout)
        .await
        .map_err(|e| match e {
            RenderFailure::TimedOut(_) => {
                ApiError::new(StatusCode::GATEWAY_TIMEOUT, "timeout", e.to_string())
            }
            RenderFailure::Invalid(_) => {
                ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid", e.to_string())
            }
            _ => ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "render_failed",
                e.to_string(),
            ),
        })?;
    Ok(([(header::CONTENT_TYPE, "application/pdf")], pdf).into_response())
}

async fn create_job(
    State(state): State<AppState>,
    Extension(AuthorizedOrigin(origin)): Extension<AuthorizedOrigin>,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    let JobRequest { content, options } = parse_json(body)?;
    check_content(&content)?;
    let options = options.unwrap_or_default();
    let copies = parse_copies(options.copies)?;
    let printer = options.printer.filter(|p| !p.trim().is_empty());
    let work = PrintWork {
        content,
        printer,
        copies,
    };
    let job = state.jobs.submit(&origin, work).map_err(|_| {
        ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "未完成的打印任务太多，请稍后再试",
        )
    })?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

async fn get_job(
    State(state): State<AppState>,
    Extension(AuthorizedOrigin(origin)): Extension<AuthorizedOrigin>,
    Path(id): Path<String>,
) -> Result<Json<Job>, ApiError> {
    state
        .jobs
        .get(&origin, &id)
        .map(Json)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found", "没有这个打印任务"))
}

pub fn print_error(e: PrintError) -> ApiError {
    let (status, code) = match e {
        PrintError::Unsupported => (StatusCode::NOT_IMPLEMENTED, "unsupported"),
        PrintError::NoPrinter => (StatusCode::NOT_FOUND, "no_printer"),
        PrintError::PrinterNotFound(_) => (StatusCode::NOT_FOUND, "printer_not_found"),
        PrintError::Spooler(_) | PrintError::Io(_) | PrintError::Cancelled => {
            (StatusCode::INTERNAL_SERVER_ERROR, "printer_error")
        }
    };
    ApiError::new(status, code, e.to_string())
}
