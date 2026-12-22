use crate::image_patch::prepare_for_showcase;
use crate::uploader::{ShowcaseMode, SteamUploader};
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::Html;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

const INDEX_HTML: &str = include_str!("../assets/index.html");

#[derive(Debug, Clone, Serialize)]
pub struct QueueItemView {
    pub id: String,
    pub name: String,
    pub size: usize,
    pub format: String,
    pub gif_patched: bool,
    pub status: String,
    pub status_label: String,
    pub result_url: Option<String>,
    pub error: Option<String>,
}

struct QueueItem {
    id: String,
    name: String,
    bytes: Vec<u8>,
    format: String,
    gif_patched: bool,
    status: String,
    status_label: String,
    result_url: Option<String>,
    error: Option<String>,
}

impl QueueItem {
    fn to_view(&self) -> QueueItemView {
        QueueItemView {
            id: self.id.clone(),
            name: self.name.clone(),
            size: self.bytes.len(),
            format: self.format.clone(),
            gif_patched: self.gif_patched,
            status: self.status.clone(),
            status_label: self.status_label.clone(),
            result_url: self.result_url.clone(),
            error: self.error.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct StateResponse {
    pub logged_in: bool,
    pub steam_id: Option<String>,
    pub busy: bool,
    pub status_message: String,
    pub items: Vec<QueueItemView>,
    pub logs: Vec<String>,
}

pub struct AppState {
    uploader: Mutex<SteamUploader>,
    queue: Mutex<Vec<QueueItem>>,
    logs: Mutex<Vec<String>>,
    busy: Mutex<bool>,
    steam_id: Mutex<Option<String>>,
    status_message: Mutex<String>,
}

impl AppState {
    pub fn new(browser_override: Option<PathBuf>, data_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            uploader: Mutex::new(SteamUploader::new(browser_override, data_dir)),
            queue: Mutex::new(Vec::new()),
            logs: Mutex::new(vec!["[就绪] 请先点击「打开浏览器登录 Steam」，再拖入图片开始上传。".to_string()]),
            busy: Mutex::new(false),
            steam_id: Mutex::new(None),
            status_message: Mutex::new("未连接 Steam 会话".to_string()),
        })
    }

    pub async fn push_log(&self, msg: impl Into<String>) {
        let mut logs = self.logs.lock().await;
        logs.push(msg.into());
        if logs.len() > 200 {
            let excess = logs.len() - 200;
            logs.drain(0..excess);
        }
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/api/state", get(state_handler))
        .route("/api/login", post(login_handler))
        .route("/api/files", post(upload_files_handler))
        .route("/api/files/:id", delete(delete_file_handler))
        .route("/api/clear", post(clear_handler))
        .route("/api/start", post(start_handler))
        .route("/api/apply-showcase", post(apply_showcase_handler))
        // Allow up to 64 MB per multipart upload (Steam max artwork size is 8 MB each)
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .with_state(state)
}

async fn index_handler() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn state_handler(State(state): State<Arc<AppState>>) -> Json<StateResponse> {
    // Passively refresh Steam session status if not currently uploading
    let busy = *state.busy.lock().await;
    if !busy {
        if let Ok(mut up) = state.uploader.try_lock() {
            if let Ok(sid) = up.check_steam_session().await {
                let mut stored = state.steam_id.lock().await;
                *stored = sid;
            }
        }
    }

    let steam_id = state.steam_id.lock().await.clone();
    let status_message = state.status_message.lock().await.clone();
    let items = state
        .queue
        .lock()
        .await
        .iter()
        .map(QueueItem::to_view)
        .collect();
    let logs = state.logs.lock().await.clone();

    Json(StateResponse {
        logged_in: steam_id.is_some(),
        steam_id,
        busy,
        status_message,
        items,
        logs,
    })
}

async fn login_handler(State(state): State<Arc<AppState>>) -> (StatusCode, Json<serde_json::Value>) {
    state.push_log("[浏览器] 正在启动隔离浏览器并打开 Steam 登录页...").await;
    *state.status_message.lock().await = "等待在浏览器中登录 Steam...".to_string();

    let res = {
        let mut up = state.uploader.lock().await;
        up.ensure_login_browser().await
    };

    match res {
        Ok(port) => {
            state
                .push_log(format!(
                    "[浏览器] 已启动 (CDP 端口 {})，请在弹出的浏览器窗口中登录您的 Steam 账号。",
                    port
                ))
                .await;
            (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
        }
        Err(err) => {
            let msg = format!("[错误] 启动浏览器失败: {}", err);
            state.push_log(&msg).await;
            *state.status_message.lock().await = "浏览器启动失败".to_string();
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": err.to_string() })),
            )
        }
    }
}

async fn upload_files_handler(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> (StatusCode, Json<serde_json::Value>) {
    let mut added = 0usize;
    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field
            .file_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "image.gif".to_string());
        if let Ok(data) = field.bytes().await {
            let prepared = prepare_for_showcase(&data, true);
            let item = QueueItem {
                id: uuid::Uuid::new_v4().to_string(),
                name: name.clone(),
                bytes: data.to_vec(),
                format: prepared.format.label().to_string(),
                gif_patched: prepared.gif_trailer_patched,
                status: "pending".to_string(),
                status_label: "等待上传".to_string(),
                result_url: None,
                error: None,
            };
            state.queue.lock().await.push(item);
            state
                .push_log(format!(
                    "[队列] 已添加 {} ({} KB, {})",
                    name,
                    data.len() / 1024,
                    prepared.format.label()
                ))
                .await;
            added += 1;
        }
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "added": added })),
    )
}

async fn delete_file_handler(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> StatusCode {
    if *state.busy.lock().await {
        return StatusCode::CONFLICT;
    }
    state.queue.lock().await.retain(|item| item.id != id);
    StatusCode::OK
}

async fn clear_handler(State(state): State<Arc<AppState>>) -> StatusCode {
    if *state.busy.lock().await {
        return StatusCode::CONFLICT;
    }
    state.queue.lock().await.clear();
    state.push_log("[队列] 已清空队列").await;
    StatusCode::OK
}

#[derive(Deserialize)]
struct StartQuery {
    mode: Option<String>,
    auto_apply: Option<bool>,
    allow_overwrite: Option<bool>,
}

fn extract_item_id(url: &str) -> Option<String> {
    url.split("id=")
        .nth(1)
        .map(|rest| rest.split('&').next().unwrap_or(rest).trim().to_string())
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
}

async fn apply_showcase_handler(
    State(state): State<Arc<AppState>>,
    Query(q): Query<StartQuery>,
) -> (StatusCode, Json<serde_json::Value>) {
    if *state.busy.lock().await {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "ok": false, "error": "任务正在进行中" })),
        );
    }
    let mode = ShowcaseMode::from_str(q.mode.as_deref().unwrap_or("artwork"));
    let item_ids: Vec<String> = state
        .queue
        .lock()
        .await
        .iter()
        .filter(|i| i.status == "done")
        .filter_map(|i| i.result_url.as_deref().and_then(extract_item_id))
        .collect();

    if item_ids.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "当前队列中没有已完成上传的作品" })),
        );
    }

    state
        .push_log(format!(
            "[展柜] 正在自动配置 {}（共 {} 个作品）并保存...",
            mode.label(),
            item_ids.len()
        ))
        .await;

    let allow_overwrite = q.allow_overwrite.unwrap_or(false);
    let res = {
        let mut up = state.uploader.lock().await;
        up.apply_to_profile_showcase(mode, &item_ids, allow_overwrite)
            .await
    };

    match res {
        Ok(msg) => {
            state.push_log(format!("[展柜] {}", msg)).await;
            (StatusCode::OK, Json(serde_json::json!({ "ok": true, "message": msg })))
        }
        Err(err) => {
            state
                .push_log(format!("[展柜失败] {}", err))
                .await;
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": err.to_string() })),
            )
        }
    }
}

async fn start_handler(
    State(state): State<Arc<AppState>>,
    Query(q): Query<StartQuery>,
) -> (StatusCode, Json<serde_json::Value>) {
    {
        let mut busy = state.busy.lock().await;
        if *busy {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "ok": false, "error": "upload already in progress" })),
            );
        }
        *busy = true;
    }

    let mode = ShowcaseMode::from_str(q.mode.as_deref().unwrap_or("artwork"));
    let auto_apply = q.auto_apply.unwrap_or(false);
    let allow_overwrite = q.allow_overwrite.unwrap_or(false);
    let state_clone = state.clone();

    tokio::spawn(async move {
        state_clone
            .push_log(format!("[上传] 开始批量上传，模式：{}", mode.label()))
            .await;

        let ids: Vec<String> = state_clone
            .queue
            .lock()
            .await
            .iter()
            .filter(|i| i.status != "done")
            .map(|i| i.id.clone())
            .collect();

        for id in ids {
            let (name, bytes) = {
                let mut q = state_clone.queue.lock().await;
                let Some(item) = q.iter_mut().find(|i| i.id == id) else {
                    continue;
                };
                item.status = "uploading".to_string();
                item.status_label = "上传中...".to_string();
                item.error = None;
                (item.name.clone(), item.bytes.clone())
            };

            state_clone
                .push_log(format!("[上传] 正在处理 {} ...", name))
                .await;

            let res = {
                let mut up = state_clone.uploader.lock().await;
                up.upload_image(&name, &bytes, mode).await
            };

            let mut q = state_clone.queue.lock().await;
            if let Some(item) = q.iter_mut().find(|i| i.id == id) {
                match res {
                    Ok(url) => {
                        item.status = "done".to_string();
                        item.status_label = "已完成".to_string();
                        item.result_url = Some(url.clone());
                        drop(q);
                        state_clone
                            .push_log(format!("[成功] {} -> {}", name, url))
                            .await;
                    }
                    Err(err) => {
                        item.status = "error".to_string();
                        item.status_label = "失败".to_string();
                        item.error = Some(err.to_string());
                        drop(q);
                        state_clone
                            .push_log(format!("[失败] {}: {}", name, err))
                            .await;
                    }
                }
            }
        }

        if auto_apply {
            let item_ids: Vec<String> = state_clone
                .queue
                .lock()
                .await
                .iter()
                .filter(|i| i.status == "done")
                .filter_map(|i| i.result_url.as_deref().and_then(extract_item_id))
                .collect();
            if !item_ids.is_empty() {
                state_clone
                    .push_log(format!(
                        "[展柜] 上传完成，正在自动添加并保存 {}（{} 个作品）...",
                        mode.label(),
                        item_ids.len()
                    ))
                    .await;
                let apply_res = {
                    let mut up = state_clone.uploader.lock().await;
                    up.apply_to_profile_showcase(mode, &item_ids, allow_overwrite)
                        .await
                };
                match apply_res {
                    Ok(msg) => state_clone.push_log(format!("[展柜] {}", msg)).await,
                    Err(err) => state_clone.push_log(format!("[展柜失败] {}", err)).await,
                }
            }
        }

        state_clone.push_log("[上传] 本批队列处理完毕。").await;
        *state_clone.busy.lock().await = false;
    });

    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}
