//! 任务状态推送：`GET /v1/ws?token=<令牌>`。
//!
//! 浏览器的 WebSocket 不能带 `Authorization` 头，所以令牌放在查询参数里，
//! 校验规则与其他受保护接口相同：令牌存在、属于请求的 `Origin`、该来源仍在允许列表里。

use crate::jobs::JobEvent;
use crate::routes::ApiError;
use crate::security::{origin_of, token_valid};
use crate::AppState;
use axum::extract::rejection::QueryRejection;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

/// 客户端发来的单条消息（及单帧）的字节上限。
const MAX_CLIENT_MESSAGE: usize = 4096;

#[derive(Deserialize)]
pub(crate) struct WsQuery {
    token: Option<String>,
}

pub(crate) async fn handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<WsQuery>, QueryRejection>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let Some(origin) = origin_of(&headers) else {
        return ApiError::bad_origin().into_response();
    };
    let token = query.ok().and_then(|Query(q)| q.token).unwrap_or_default();
    if !token_valid(&state, &token, &origin) {
        return ApiError::unauthorized().into_response();
    }
    let Ok(upgrade) = upgrade else {
        return ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "该接口只接受 WebSocket 连接",
        )
        .into_response();
    };
    // 握手前就订阅，握手完成前发生的状态变化也不会漏掉。
    let events = state.jobs.subscribe();
    // 客户端不需要发送大消息，限制大小，免得一个连接占用大量内存。
    upgrade
        .max_message_size(MAX_CLIENT_MESSAGE)
        .max_frame_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| push(socket, state, token, origin, events))
}

/// 把本来源的状态变化推给客户端。每收到一条消息（状态变化或客户端消息）都复查令牌，失效时关闭连接。
async fn push(
    mut socket: WebSocket,
    state: AppState,
    token: String,
    origin: String,
    mut events: tokio::sync::broadcast::Receiver<JobEvent>,
) {
    loop {
        tokio::select! {
            event = events.recv() => {
                let event = match event {
                    Ok(event) => event,
                    // 客户端读得太慢，丢掉了一些消息；继续推送后面的。
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                };
                if !token_valid(&state, &token, &origin) {
                    break;
                }
                if event.origin != origin {
                    continue;
                }
                let text = json!({ "type": "job", "job": event.job }).to_string();
                if socket.send(Message::Text(text.into())).await.is_err() {
                    return;
                }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => {
                    if !token_valid(&state, &token, &origin) {
                        break;
                    }
                }
            },
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}
