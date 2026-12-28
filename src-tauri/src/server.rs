use crate::client::urlencoding;
use crate::conflict::{is_addlog_data, merge_addlog_stores, ConflictStore};
use crate::paths::{ensure_inside_real, normalize_rel, safe_join, PART_PREFIX};
use crate::service::Service;
use crate::util::{constant_time_eq, human_size, normalize_short_code, now_iso, sha256_file};
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

const MAX_UPLOAD: u64 = 8 * 1024 * 1024 * 1024;
const MANIFEST_LIMIT: usize = 1_000_000;

pub fn router(service: Arc<Service>) -> Router {
    Router::new().fallback(any(handle)).with_state(service)
}

fn json_resp(status: StatusCode, value: Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        value.to_string(),
    )
        .into_response()
}

fn err_resp(status: StatusCode, message: &str) -> Response {
    json_resp(status, json!({ "ok": false, "error": message }))
}

fn query_param(query: &str, name: &str) -> String {
    for pair in query.split('&') {
        let mut it = pair.splitn(2, '=');
        let key = it.next().unwrap_or("");
        if key == name {
            let raw = it.next().unwrap_or("");
            return percent_decode(raw);
        }
    }
    String::new()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&input[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn bearer(headers: &HeaderMap) -> String {
    if let Some(value) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if value.to_lowercase().starts_with("bearer ") {
            return value[7..].trim().to_string();
        }
    }
    headers
        .get("x-handoff-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn sender_of(headers: &HeaderMap) -> String {
    headers
        .get("x-handoff-node")
        .and_then(|v| v.to_str().ok())
        .map(|s| percent_decode(s).trim().chars().take(64).collect())
        .unwrap_or_default()
}

async fn read_json(req: Request) -> Result<Value, String> {
    let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
        .await
        .map_err(|_| "请求体过大".to_string())?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice::<Value>(&bytes).map_err(|_| "请求不是合法的 JSON".to_string())
}

async fn handle(State(service): State<Arc<Service>>, req: Request) -> Response {
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string())
        .unwrap_or_default();
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let headers = req.headers().clone();

    if path == "/api/v1/resolve" {
        if method != Method::POST {
            return err_resp(StatusCode::METHOD_NOT_ALLOWED, "方法不允许");
        }
        if let Err(message) = service.check_resolve_allowed(&peer_ip) {
            return err_resp(StatusCode::TOO_MANY_REQUESTS, &message);
        }
        let body = match read_json(req).await {
            Ok(v) => v,
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
        };
        let code = normalize_short_code(body.get("code").and_then(|v| v.as_str()).unwrap_or(""));
        if code.len() != 8 {
            service.note_resolve_failure(&peer_ip);
            return err_resp(StatusCode::UNAUTHORIZED, "共享码无效");
        }
        let share = service.state.find_share_by_code(&code);
        let Some(share) = share else {
            service.note_resolve_failure(&peer_ip);
            return err_resp(StatusCode::UNAUTHORIZED, "共享码无效");
        };
        return json_resp(
            StatusCode::OK,
            json!({
                "ok": true,
                "node": service.state.node_name(),
                "port": service.port(),
                "shareId": share.get("id").cloned().unwrap_or(json!("")),
                "token": share.get("token").cloned().unwrap_or(json!("")),
                "share": { "id": share.get("id").cloned().unwrap_or(json!("")), "name": share.get("name").cloned().unwrap_or(json!("")) },
                "perms": { "delete": share.get("allowDelete").and_then(|v| v.as_bool()).unwrap_or(false), "mkdir": share.get("allowMkdir").and_then(|v| v.as_bool()).unwrap_or(true) }
            }),
        );
    }

    let rest = path.strip_prefix("/api/v1/shares/").unwrap_or("");
    let mut parts = rest.splitn(3, '/');
    let share_id = parts.next().unwrap_or("");
    let action = parts.next().unwrap_or("");
    if share_id.is_empty() || action.is_empty() {
        return err_resp(StatusCode::NOT_FOUND, "Not found");
    }
    let Some(share) = service.state.get_share(share_id) else {
        return err_resp(StatusCode::NOT_FOUND, "共享不存在");
    };
    let token = share.get("token").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if !constant_time_eq(&bearer(&headers), &token) {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        return err_resp(StatusCode::UNAUTHORIZED, "共享码无效");
    }

    let share_path = share.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let share_root = PathBuf::from(&share_path);

    match action {
        "ping" => {
            if method != Method::GET {
                return err_resp(StatusCode::METHOD_NOT_ALLOWED, "方法不允许");
            }
            json_resp(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "node": service.state.node_name(),
                    "share": { "id": share_id, "name": share.get("name").cloned().unwrap_or(json!("")) },
                    "perms": {
                        "delete": share.get("allowDelete").and_then(|v| v.as_bool()).unwrap_or(false),
                        "mkdir": share.get("allowMkdir").and_then(|v| v.as_bool()).unwrap_or(true)
                    }
                }),
            )
        }
        "manifest" => {
            if method != Method::GET {
                return err_resp(StatusCode::METHOD_NOT_ALLOWED, "方法不允许");
            }
            let root = share_root.clone();
            let result = tokio::task::spawn_blocking(move || build_manifest(&root)).await;
            match result {
                Ok(Ok(value)) => json_resp(StatusCode::OK, value),
                Ok(Err(e)) => err_resp(StatusCode::BAD_REQUEST, &e),
                Err(_) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "读取清单失败"),
            }
        }
        "mkdir" => {
            if method != Method::POST {
                return err_resp(StatusCode::METHOD_NOT_ALLOWED, "方法不允许");
            }
            if !share.get("allowMkdir").and_then(|v| v.as_bool()).unwrap_or(true) {
                return err_resp(StatusCode::FORBIDDEN, "不允许新建文件夹");
            }
            let body = match read_json(req).await {
                Ok(v) => v,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            let rel = match normalize_rel(body.get("path").and_then(|v| v.as_str()).unwrap_or("")) {
                Ok(v) => v,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            if rel.is_empty() {
                return err_resp(StatusCode::BAD_REQUEST, "缺少 path");
            }
            let target = match safe_join(&share_root, &rel) {
                Ok(p) => p,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            if let Err(e) = std::fs::create_dir_all(&target) {
                return err_resp(StatusCode::BAD_REQUEST, &format!("创建失败：{}", e));
            }
            if let Err(e) = ensure_inside_real(&share_root, &target) {
                return err_resp(StatusCode::BAD_REQUEST, &e);
            }
            json_resp(StatusCode::OK, json!({ "ok": true, "path": rel }))
        }
        "rmdir" => {
            if method != Method::POST {
                return err_resp(StatusCode::METHOD_NOT_ALLOWED, "方法不允许");
            }
            if !share.get("allowDelete").and_then(|v| v.as_bool()).unwrap_or(false) {
                return err_resp(StatusCode::FORBIDDEN, "不允许删除文件");
            }
            let body = match read_json(req).await {
                Ok(v) => v,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            let rel = match normalize_rel(body.get("path").and_then(|v| v.as_str()).unwrap_or("")) {
                Ok(v) => v,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            if rel.is_empty() {
                return err_resp(StatusCode::BAD_REQUEST, "缺少 path");
            }
            let target = match safe_join(&share_root, &rel) {
                Ok(p) => p,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            if !target.exists() {
                return json_resp(StatusCode::OK, json!({ "ok": true, "path": rel }));
            }
            let meta = match std::fs::metadata(&target) {
                Ok(m) => m,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &format!("删除失败：{}", e)),
            };
            if !meta.is_dir() {
                return err_resp(StatusCode::BAD_REQUEST, "目标不是文件夹");
            }
            if let Err(e) = ensure_inside_real(&share_root, &target) {
                return err_resp(StatusCode::BAD_REQUEST, &e);
            }
            match std::fs::remove_dir(&target) {
                Ok(_) => json_resp(StatusCode::OK, json!({ "ok": true, "path": rel })),
                Err(e) => err_resp(StatusCode::CONFLICT, &format!("文件夹非空或无法删除：{}", e)),
            }
        }
        "rename" => {
            if method != Method::POST {
                return err_resp(StatusCode::METHOD_NOT_ALLOWED, "方法不允许");
            }
            let body = match read_json(req).await {
                Ok(v) => v,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            let from = match normalize_rel(body.get("from").and_then(|v| v.as_str()).unwrap_or("")) {
                Ok(v) => v,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            let to = match normalize_rel(body.get("to").and_then(|v| v.as_str()).unwrap_or("")) {
                Ok(v) => v,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            if from.is_empty() || to.is_empty() {
                return err_resp(StatusCode::BAD_REQUEST, "缺少路径");
            }
            if from == to {
                return json_resp(StatusCode::OK, json!({ "ok": true, "from": from, "to": to }));
            }
            let source = match safe_join(&share_root, &from) {
                Ok(p) => p,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            let target = match safe_join(&share_root, &to) {
                Ok(p) => p,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
            };
            let meta = match std::fs::metadata(&source) {
                Ok(m) => m,
                Err(_) => return err_resp(StatusCode::NOT_FOUND, "原文件不存在"),
            };
            if let Err(e) = ensure_inside_real(&share_root, &source) {
                return err_resp(StatusCode::BAD_REQUEST, &e);
            }
            if let Some(parent) = target.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = ensure_inside_real(&share_root, &target) {
                return err_resp(StatusCode::BAD_REQUEST, &e);
            }
            let mut rename_result = std::fs::rename(&source, &target);
            if rename_result.is_err() && target.exists() {
                let _ = std::fs::remove_file(&target);
                rename_result = std::fs::rename(&source, &target);
            }
            if let Err(e) = rename_result {
                return err_resp(StatusCode::BAD_REQUEST, &format!("重命名失败：{}", e));
            }
            service.note_rename(share_id, &from, &to, &sender_of(&headers));
            json_resp(StatusCode::OK, json!({ "ok": true, "from": from, "to": to }))
        }
        "file" => {
            if method == Method::GET {
                let rel = match normalize_rel(&query_param(&query, "path")) {
                    Ok(v) => v,
                    Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
                };
                if rel.is_empty() {
                    return err_resp(StatusCode::BAD_REQUEST, "缺少 path");
                }
                let target = match safe_join(&share_root, &rel) {
                    Ok(p) => p,
                    Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
                };
                if !target.is_file() {
                    return err_resp(StatusCode::NOT_FOUND, "文件不存在");
                }
                if let Err(e) = ensure_inside_real(&share_root, &target) {
                    return err_resp(StatusCode::BAD_REQUEST, &e);
                }
                return match std::fs::read(&target) {
                    Ok(bytes) => (
                        StatusCode::OK,
                        [
                            (header::CONTENT_TYPE, "application/octet-stream"),
                            (header::CACHE_CONTROL, "no-store"),
                        ],
                        bytes,
                    )
                        .into_response(),
                    Err(e) => err_resp(StatusCode::BAD_REQUEST, &format!("读取失败：{}", e)),
                };
            }
            if method == Method::PUT {
                return handle_upload(service.clone(), share.clone(), share_id.to_string(), &query, &headers, req).await;
            }
            if method == Method::DELETE {
                if !share.get("allowDelete").and_then(|v| v.as_bool()).unwrap_or(false) {
                    return err_resp(StatusCode::FORBIDDEN, "不允许删除文件");
                }
                let rel = match normalize_rel(&query_param(&query, "path")) {
                    Ok(v) => v,
                    Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
                };
                if rel.is_empty() {
                    return err_resp(StatusCode::BAD_REQUEST, "缺少 path");
                }
                let target = match safe_join(&share_root, &rel) {
                    Ok(p) => p,
                    Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
                };
                if target.exists() {
                    if let Ok(meta) = std::fs::metadata(&target) {
                        if meta.is_dir() {
                            return err_resp(StatusCode::BAD_REQUEST, "目标是一个文件夹");
                        }
                    }
                    if let Err(e) = ensure_inside_real(&share_root, &target) {
                        return err_resp(StatusCode::BAD_REQUEST, &e);
                    }
                    if share.get("protectLocal").and_then(|v| v.as_bool()).unwrap_or(false) {
                        let local_hash = sha256_file(&target).unwrap_or_default();
                        let baseline = service.conflicts.get_baseline(share_id, &rel);
                        if baseline.as_deref() != Some(local_hash.as_str()) {
                            if let Some(baseline) = baseline {
                                if baseline == local_hash {
                                    // 理论上不会进入这里；保留判断可读性
                                }
                            }
                            service.note_delete_conflict(share_id, &rel, &sender_of(&headers));
                            return json_resp(StatusCode::OK, json!({ "ok": true, "path": rel, "conflict": "preserved" }));
                        }
                    }
                    let _ = std::fs::remove_file(&target);
                    service.conflicts.remove_baseline(share_id, &rel);
                }
                return json_resp(StatusCode::OK, json!({ "ok": true, "path": rel }));
            }
            err_resp(StatusCode::METHOD_NOT_ALLOWED, "方法不允许")
        }
        _ => err_resp(StatusCode::NOT_FOUND, "Not found"),
    }
}

fn build_manifest(root: &Path) -> Result<Value, String> {
    let mut files = serde_json::Map::new();
    let mut count = 0usize;
    let mut truncated = false;
    let walker = walkdir::WalkDir::new(root).follow_links(false).into_iter();
    for entry in walker.filter_entry(|e| {
        let name = e.file_name().to_string_lossy();
        !name.starts_with(".handoff")
    }) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        if count >= MANIFEST_LIMIT {
            truncated = true;
            break;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let rel = entry
            .path()
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        files.insert(rel, json!([meta.len(), mtime]));
        count += 1;
    }
    let mut out = serde_json::Map::new();
    out.insert("ok".to_string(), json!(true));
    out.insert("files".to_string(), Value::Object(files));
    if truncated {
        out.insert("truncated".to_string(), json!(true));
    }
    Ok(Value::Object(out))
}

async fn handle_upload(
    service: Arc<Service>,
    share: Value,
    share_id: String,
    query: &str,
    headers: &HeaderMap,
    req: Request,
) -> Response {
    let length: u64 = match headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|s| s.parse().ok()) {
        Some(v) => v,
        None => return err_resp(StatusCode::LENGTH_REQUIRED, "缺少 Content-Length"),
    };
    if length > MAX_UPLOAD {
        return err_resp(StatusCode::PAYLOAD_TOO_LARGE, "文件超过单文件大小上限");
    }
    let rel = match normalize_rel(&query_param(query, "path")) {
        Ok(v) => v,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
    };
    if rel.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "缺少 path");
    }
    let share_root = PathBuf::from(share.get("path").and_then(|v| v.as_str()).unwrap_or(""));
    let dest = match safe_join(&share_root, &rel) {
        Ok(p) => p,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
    };
    let parent = dest.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| share_root.clone());
    if let Err(e) = std::fs::create_dir_all(&parent) {
        return err_resp(StatusCode::BAD_REQUEST, &format!("写入失败：{}", e));
    }
    if let Err(e) = ensure_inside_real(&share_root, &dest) {
        return err_resp(StatusCode::BAD_REQUEST, &e);
    }
    let existing_file = dest.is_file();
    if dest.is_dir() {
        return err_resp(StatusCode::BAD_REQUEST, "目标是一个文件夹");
    }
    let tmp = parent.join(format!(".handoff-{}.part", uuid::Uuid::new_v4()));
    let mut body_stream = req.into_body().into_data_stream();
    let mut file = match tokio::fs::File::create(&tmp).await {
        Ok(f) => f,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, &format!("写入失败：{}", e)),
    };
    let mut written: u64 = 0;
    while let Some(chunk) = body_stream.next().await {
        let Ok(bytes) = chunk else {
            let _ = tokio::fs::remove_file(&tmp).await;
            return err_resp(StatusCode::BAD_REQUEST, "上传中断");
        };
        written += bytes.len() as u64;
        if written > MAX_UPLOAD {
            let _ = file.shutdown().await;
            let _ = tokio::fs::remove_file(&tmp).await;
            return err_resp(StatusCode::PAYLOAD_TOO_LARGE, "文件超过单文件大小上限");
        }
        if let Err(e) = file.write_all(&bytes).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return err_resp(StatusCode::BAD_REQUEST, &format!("写入失败：{}", e));
        }
    }
    let _ = file.flush().await;
    drop(file);

    let incoming_hash = match sha256_file(&tmp) {
        Ok(h) => h,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return err_resp(StatusCode::BAD_REQUEST, &format!("写入失败：{}", e));
        }
    };

    let mut conflict = String::new();
    let mut backup = String::new();
    let mut handled = false;

    let protect = share.get("protectLocal").and_then(|v| v.as_bool()).unwrap_or(false);
    if protect && existing_file {
        let local_hash = sha256_file(&dest).unwrap_or_default();
        if local_hash != incoming_hash {
            let baseline = service.conflicts.get_baseline(&share_id, &rel);
            if baseline.as_deref() != Some(local_hash.as_str()) {
                backup = service.conflicts.stash_conflict(&share_id, &rel, &tmp).unwrap_or_default();
                if is_addlog_data(&rel) {
                    let merged_result = (|| -> Result<(), String> {
                        let local_raw: Value = serde_json::from_str(&std::fs::read_to_string(&dest).map_err(|e| e.to_string())?)
                            .map_err(|e| e.to_string())?;
                        let remote_raw: Value = serde_json::from_str(&std::fs::read_to_string(&tmp).map_err(|e| e.to_string())?)
                            .map_err(|e| e.to_string())?;
                        let merged = merge_addlog_stores(&local_raw, &remote_raw);
                        let merge_tmp = parent.join(format!(".handoff-merge-{}.tmp", uuid::Uuid::new_v4()));
                        let text = format!("{}\n", serde_json::to_string_pretty(&merged).map_err(|e| e.to_string())?);
                        std::fs::write(&merge_tmp, text).map_err(|e| e.to_string())?;
                        std::fs::rename(&merge_tmp, &dest).map_err(|e| e.to_string())?;
                        service.conflicts.set_baseline(&share_id, &rel, &incoming_hash);
                        Ok(())
                    })();
                    if merged_result.is_ok() {
                        conflict = "merged".to_string();
                    } else {
                        conflict = "preserved".to_string();
                    }
                } else {
                    conflict = "preserved".to_string();
                }
                let _ = std::fs::remove_file(&tmp);
                handled = true;
            }
        }
    }

    if !handled {
        if dest.exists() {
            if let Err(e) = std::fs::remove_file(&dest) {
                let _ = std::fs::remove_file(&tmp);
                return err_resp(StatusCode::BAD_REQUEST, &format!("写入失败：{}", e));
            }
        }
        if let Err(e) = std::fs::rename(&tmp, &dest) {
            let _ = std::fs::remove_file(&tmp);
            return err_resp(StatusCode::BAD_REQUEST, &format!("写入失败：{}", e));
        }
        service.conflicts.set_baseline(&share_id, &rel, &incoming_hash);
        if let Some(mtime) = headers.get("x-handoff-mtime").and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<i64>().ok()) {
            if mtime > 0 {
                let _ = filetime::set_file_mtime(&dest, filetime::FileTime::from_unix_time(mtime / 1000, ((mtime % 1000) * 1_000_000) as u32));
            }
        }
    }

    service.state.touch_share(&share_id, length);
    service.note_upload(&share_id, &rel, length, &sender_of(headers), &conflict, &backup);
    let mut payload = json!({ "ok": true, "path": rel, "size": length });
    if !conflict.is_empty() {
        payload["conflict"] = json!(conflict);
        payload["backup"] = json!(backup);
    }
    json_resp(StatusCode::OK, payload)
}

#[allow(dead_code)]
pub fn print_upload_summary(rel: &str, size: u64) -> String {
    format!("收到 {}（{}）", rel, human_size(size))
}

#[allow(dead_code)]
pub fn temp_name() -> String {
    format!("{}{}", PART_PREFIX, now_iso())
}

#[allow(dead_code)]
pub fn encode_query_value(rel: &str) -> String {
    urlencoding(rel)
}
