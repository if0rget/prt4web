//! 请求的安全检查：Host 校验、Origin 规范化、跨域应答、令牌校验。

use crate::routes::ApiError;
use crate::AppState;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::{self, HeaderMap, HeaderValue};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;

/// 跨域时对任意合法来源都回显的接口；其他接口只回显允许列表里的来源。
const PUBLIC_PATHS: [&str; 2] = ["/v1/ping", "/v1/auth/request"];

/// 允许出现在 `Host` 头里的主机名和端口。
///
/// 只认可明确列出的主机名，防止 DNS 重绑定：恶意域名解析到 127.0.0.1 时，
/// 浏览器发来的 `Host` 仍是那个域名。
#[derive(Debug, Clone)]
pub struct HostPolicy {
    hostnames: Vec<String>,
    port: Option<u16>,
}

impl HostPolicy {
    /// 只允许 `127.0.0.1` 与 `localhost`。`port` 为监听端口；`None` 表示不检查端口值（仅用于未绑定端口的测试）。
    pub fn loopback(port: Option<u16>) -> Self {
        Self {
            hostnames: vec!["127.0.0.1".into(), "localhost".into()],
            port,
        }
    }

    /// 额外允许一个主机名（例如 HTTPS 证书上的域名）。`*.example.com` 匹配恰好多一级的
    /// `a.example.com`，不匹配 `example.com` 和 `a.b.example.com`。比较不区分大小写；
    /// 末尾带点的写法（`print.test.`）不视为同一主机名。
    pub fn with_hostname(mut self, hostname: &str) -> Self {
        self.hostnames.push(hostname.to_ascii_lowercase());
        self
    }

    /// `host` 必须是 `<主机名>:<端口>`，主机名在列表中，端口与监听端口一致。
    pub fn allows(&self, host: &str) -> bool {
        let Some((name, port)) = host.rsplit_once(':') else {
            return false;
        };
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let Ok(port) = port.parse::<u16>() else {
            return false;
        };
        if self.port.is_some_and(|bound| bound != port) {
            return false;
        }
        let name = name.to_ascii_lowercase();
        self.hostnames
            .iter()
            .any(|allowed| hostname_matches(allowed, &name))
    }
}

/// `pattern` 已是小写；`*.` 开头时通配恰好一级非空标签。
fn hostname_matches(pattern: &str, name: &str) -> bool {
    match pattern.strip_prefix("*.") {
        Some(suffix) => name
            .strip_suffix(suffix)
            .and_then(|head| head.strip_suffix('.'))
            .is_some_and(|label| !label.is_empty() && !label.contains('.')),
        None => pattern == name,
    }
}

/// 把 `Origin` 头规范化成 `scheme://host[:port]`（协议与主机名小写）。
///
/// 只接受 `http`/`https`，拒绝带路径、查询、片段、用户信息、空白或非 ASCII 字符的值，
/// 以及 `null`、`file://` 等。不合法时返回 `None`。
pub fn normalize_origin(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let allowed =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']');
    if rest.is_empty() || !rest.chars().all(allowed) {
        return None;
    }
    let (host, port) = if let Some(v6) = rest.strip_prefix('[') {
        let (inner, after) = v6.split_once(']')?;
        if inner.is_empty()
            || !inner
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return None;
        }
        match after {
            "" => (inner, None),
            _ => (inner, Some(after.strip_prefix(':')?)),
        }
    } else {
        match rest.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (rest, None),
        }
    };
    if host.is_empty() || host.contains(['[', ']']) {
        return None;
    }
    if let Some(port) = port {
        if port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().is_err()
        {
            return None;
        }
    }
    Some(lower)
}

/// 请求中合法且已规范化的 `Origin`。缺失或不合法时以 `403 bad_origin` 拒绝。
pub struct RequestOrigin(pub String);

impl<S: Send + Sync> FromRequestParts<S> for RequestOrigin {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        origin_of(&parts.headers)
            .map(RequestOrigin)
            .ok_or_else(ApiError::bad_origin)
    }
}

/// 通过令牌校验的来源，由 [`require_token`] 放进请求扩展，供受保护的接口使用。
#[derive(Debug, Clone)]
pub struct AuthorizedOrigin(pub String);

pub(crate) fn origin_of(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(normalize_origin)
}

/// 所有接口：`Host` 不在允许范围内时返回 403。
pub async fn check_host(
    State(policy): State<Arc<HostPolicy>>,
    req: Request,
    next: Next,
) -> Response {
    let host = match req.headers().get(header::HOST) {
        Some(value) => value.to_str().ok().map(str::to_string),
        None => req.uri().authority().map(|a| a.as_str().to_string()),
    };
    if host.is_some_and(|h| policy.allows(&h)) {
        next.run(req).await
    } else {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden_host",
            "只接受发往本机地址的请求",
        )
        .into_response()
    }
}

/// 跨域应答。公开接口回显任意合法来源，其他接口只回显允许列表里的来源；
/// `OPTIONS` 预检直接以 204 应答，不进入后续处理。
pub async fn cors(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let echo = req.headers().get(header::ORIGIN).cloned().filter(|raw| {
        match raw.to_str().ok().and_then(normalize_origin) {
            Some(origin) => {
                PUBLIC_PATHS.contains(&req.uri().path()) || state.deps.allowlist.contains(&origin)
            }
            None => false,
        }
    });

    let preflight = req.method() == Method::OPTIONS;
    let mut resp = if preflight {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let headers = resp.headers_mut();
    headers.append(header::VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = echo {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        if preflight {
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("authorization, content-type"),
            );
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, POST"),
            );
            headers.insert(
                "access-control-allow-private-network",
                HeaderValue::from_static("true"),
            );
            headers.insert(
                header::ACCESS_CONTROL_MAX_AGE,
                HeaderValue::from_static("600"),
            );
        }
    }
    resp
}

/// 令牌存在、属于 `origin`，且该来源仍在允许列表里。
pub(crate) fn token_valid(state: &AppState, token: &str, origin: &str) -> bool {
    state
        .tokens
        .origin_of(token)
        .is_some_and(|owner| owner == origin && state.deps.allowlist.contains(origin))
}

/// 受保护接口：要求 `Authorization: Bearer <令牌>`，令牌属于请求的来源，且该来源仍在允许列表里。
pub async fn require_token(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(origin) = origin_of(req.headers()) else {
        return ApiError::bad_origin().into_response();
    };
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if !token.is_some_and(|t| token_valid(&state, t, &origin)) {
        return ApiError::unauthorized().into_response();
    }
    req.extensions_mut().insert(AuthorizedOrigin(origin));
    next.run(req).await
}
