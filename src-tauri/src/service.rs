use crate::client::{resolve_share, Peer};
use crate::conflict::ConflictStore;
use crate::paths::{is_inside, normalize_rel, safe_join};
use crate::server;
use crate::state::State;
use crate::util::{
    format_host_port, format_short_code, human_size, is_valid_short_code, local_addresses, new_token, normalize_short_code,
    now_iso, parse_host_input,
};
use crate::watcher;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

pub struct Logger {
    buffer: Vec<Value>,
    seq: u64,
    file: PathBuf,
    capacity: usize,
}

impl Logger {
    pub fn new(file: PathBuf) -> Self {
        Self { buffer: Vec::new(), seq: 0, file, capacity: 800 }
    }

    pub fn log(&mut self, level: &str, message: &str, extra: Option<Value>) -> Value {
        self.seq += 1;
        let mut record = json!({
            "seq": self.seq,
            "ts": now_iso(),
            "level": level,
            "msg": message
        });
        if let (Some(Value::Object(map)), Some(obj)) = (extra, record.as_object_mut()) {
            for (k, v) in map {
                if !v.is_null() {
                    obj.insert(k, v);
                }
            }
        }
        self.buffer.push(record.clone());
        if self.buffer.len() > self.capacity {
            let overflow = self.buffer.len() - self.capacity;
            self.buffer.drain(0..overflow);
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&self.file) {
            let _ = writeln!(file, "{}", record);
        }
        record
    }

    pub fn since(&self, seq: u64) -> Vec<Value> {
        self.buffer
            .iter()
            .filter(|r| r.get("seq").and_then(|v| v.as_u64()).unwrap_or(0) > seq)
            .cloned()
            .collect()
    }
}

pub struct Service {
    pub state: Arc<State>,
    pub conflicts: Arc<ConflictStore>,
    pub logger: Mutex<Logger>,
    pub port: AtomicU16,
    workers: Mutex<HashMap<String, JoinHandle<()>>>,
    resolve_failures: Mutex<HashMap<String, (u32, Instant)>>,
    server_handle: Mutex<Option<JoinHandle<()>>>,
    pub version: String,
    pub repo: String,
}

impl Service {
    pub fn new(data_dir: &Path, version: &str, repo: &str) -> Arc<Self> {
        let state = Arc::new(State::new(data_dir));
        let conflicts = Arc::new(ConflictStore::new(data_dir));
        let logger = Logger::new(data_dir.join("handoff.log"));
        let port = state.port();
        Arc::new(Self {
            state,
            conflicts,
            logger: Mutex::new(logger),
            port: AtomicU16::new(port),
            workers: Mutex::new(HashMap::new()),
            resolve_failures: Mutex::new(HashMap::new()),
            server_handle: Mutex::new(None),
            version: version.to_string(),
            repo: repo.to_string(),
        })
    }

    pub fn log(&self, level: &str, message: &str) -> Value {
        self.logger.lock().unwrap_or_else(|e| e.into_inner()).log(level, message, None)
    }

    pub fn log_with(&self, level: &str, message: &str, extra: Option<Value>) -> Value {
        self.logger.lock().unwrap_or_else(|e| e.into_inner()).log(level, message, extra)
    }

    pub fn update_settings(self: &Arc<Self>, payload: &Value) -> Result<Value, String> {
        let before = self.state.node_name();
        let view = self.state.update_settings(payload)?;
        if view.get("nodeName").and_then(|v| v.as_str()).unwrap_or("") != before {
            self.restart_all_links();
        }
        self.log("info", "设置已更新");
        Ok(view)
    }

    pub fn logs_since(&self, seq: u64) -> Vec<Value> {
        self.logger.lock().unwrap_or_else(|e| e.into_inner()).since(seq)
    }

    pub fn port(&self) -> u16 {
        let p = self.port.load(Ordering::Relaxed);
        if p == 0 {
            self.state.port()
        } else {
            p
        }
    }

    pub async fn start(self: &Arc<Self>) {
        if self.server_handle.lock().unwrap().is_some() {
            return;
        }
        let desired = self.state.port().max(1);
        let mut listener = None;
        let mut chosen = desired;
        for offset in 0..20u16 {
            let candidate = desired.saturating_add(offset);
            if let Ok(l) = tokio::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, candidate)).await {
                listener = Some(l);
                chosen = candidate;
                break;
            }
        }
        let Some(listener) = listener else {
            self.log("error", "无法监听端口");
            return;
        };
        self.port.store(chosen, Ordering::Relaxed);
        self.state.set_port(chosen);
        self.state.save();
        let app = server::router(self.clone()).into_make_service_with_connect_info::<SocketAddr>();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        *self.server_handle.lock().unwrap() = Some(handle);
        self.start_enabled_links();
        self.log("info", &format!("Handoff 已启动，端口 {}", chosen));
    }

    pub fn stop(&self) {
        if let Some(handle) = self.server_handle.lock().unwrap().take() {
            handle.abort();
        }
        let workers: Vec<JoinHandle<()>> = self.workers.lock().unwrap().drain().map(|(_, h)| h).collect();
        for handle in workers {
            handle.abort();
        }
        self.state.save();
    }

    pub fn check_resolve_allowed(&self, ip: &str) -> Result<(), String> {
        let mut map = self.resolve_failures.lock().unwrap();
        let now = Instant::now();
        if let Some((count, since)) = map.get(ip) {
            if now.duration_since(*since) < Duration::from_secs(60) && *count >= 8 {
                return Err("尝试次数过多，请稍后再试".to_string());
            }
        }
        map.retain(|_, (_, since)| now.duration_since(*since) < Duration::from_secs(60));
        Ok(())
    }

    pub fn note_resolve_failure(&self, ip: &str) {
        let mut map = self.resolve_failures.lock().unwrap();
        let entry = map.entry(ip.to_string()).or_insert((0, Instant::now()));
        if entry.1.elapsed() > Duration::from_secs(60) {
            *entry = (0, Instant::now());
        }
        entry.0 += 1;
    }

    pub fn note_upload(&self, share_id: &str, rel: &str, size: u64, by: &str, conflict: &str, backup: &str) {
        if conflict == "preserved" || conflict == "merged" {
            let label = if conflict == "merged" { "已合并日志数据" } else { "保留本地修改" };
            let suffix = if backup.is_empty() { String::new() } else { format!("（远端版本另存 {}）", backup) };
            self.log_with(
                "warn",
                &format!("冲突保护 {}：{}{}", rel, label, suffix),
                Some(json!({ "share": share_id, "by": if by.is_empty() { Value::Null } else { json!(by) } })),
            );
            return;
        }
        let suffix = if by.is_empty() { String::new() } else { format!(" · 来自 {}", by) };
        self.log_with(
            "ok",
            &format!("收到 {}（{}）{}", rel, human_size(size), suffix),
            Some(json!({ "share": share_id, "by": if by.is_empty() { Value::Null } else { json!(by) } })),
        );
    }

    pub fn note_rename(&self, share_id: &str, from: &str, to: &str, by: &str) {
        let suffix = if by.is_empty() { String::new() } else { format!("（来自 {}）", by) };
        self.log_with(
            "info",
            &format!("重命名 {} → {}{}", from, to, suffix),
            Some(json!({ "share": share_id, "by": if by.is_empty() { Value::Null } else { json!(by) } })),
        );
    }

    pub fn note_delete_conflict(&self, share_id: &str, rel: &str, by: &str) {
        let suffix = if by.is_empty() { String::new() } else { format!("（来自 {}）", by) };
        self.log_with(
            "warn",
            &format!("冲突保护 {}：本地文件已被修改，未跟随远端删除{}", rel, suffix),
            Some(json!({ "share": share_id })),
        );
    }

    pub fn share_view(&self, share: &Value) -> Value {
        let mut out = share.clone();
        let raw = share.get("code").and_then(|v| v.as_str()).unwrap_or("");
        out["code"] = json!(format_short_code(raw));
        out["pair"] = json!(format_short_code(raw));
        out
    }

    pub fn get_state(&self) -> Value {
        let snapshot = self.state.snapshot();
        let addresses = local_addresses();
        let display = addresses.first().cloned();
        let shares: Vec<Value> = snapshot
            .get("shares")
            .and_then(|v| v.as_array())
            .map(|list| list.iter().map(|s| self.share_view(s)).collect())
            .unwrap_or_default();
        let links: Vec<Value> = snapshot
            .get("links")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .map(|l| {
                        let mut out = l.clone();
                        out["localAddress"] = Value::Null;
                        out
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "version": self.version,
            "node": snapshot.get("nodeName").cloned().unwrap_or(json!("Handoff")),
            "port": self.port(),
            "addresses": addresses,
            "displayAddress": display,
            "dataDir": self.state.data_dir().to_string_lossy(),
            "settings": self.state.settings_view(),
            "shares": shares,
            "links": links
        })
    }

    /* ---------------------------------------------------------------- shares */

    fn validate_share_path(&self, raw: &str, creating: bool) -> Result<PathBuf, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(if creating { "请选择要共享的文件夹".to_string() } else { "请选择文件夹".to_string() });
        }
        let target = std::path::absolute(trimmed).map_err(|e| format!("无法使用该文件夹：{}", e))?;
        if target.parent().is_none() {
            return Err(if creating { "不能共享磁盘根目录".to_string() } else { "不能使用磁盘根目录".to_string() });
        }
        if is_inside(&target, self.state.data_dir()) || is_inside(self.state.data_dir(), &target) {
            return Err("不能使用程序数据目录或其父目录".to_string());
        }
        std::fs::create_dir_all(&target).map_err(|e| format!("无法使用该文件夹：{}", e))?;
        if !target.is_dir() {
            return Err("该路径不是文件夹".to_string());
        }
        Ok(target)
    }

    pub fn create_share(&self, payload: &Value) -> Result<Value, String> {
        let target = self.validate_share_path(payload.get("path").and_then(|v| v.as_str()).unwrap_or(""), true)?;
        let name = payload.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let name = if name.is_empty() {
            crate::paths::file_name_of(&target)
        } else {
            name
        };
        let share = self.state.add_share(
            &name,
            &target.to_string_lossy(),
            payload.get("allowDelete").and_then(|v| v.as_bool()).unwrap_or(false),
            payload.get("allowMkdir").and_then(|v| v.as_bool()).unwrap_or(true),
            payload.get("protectLocal").and_then(|v| v.as_bool()).unwrap_or(true),
        );
        self.log_with("ok", &format!("新建共享：{} → {}", name, target.display()), Some(json!({ "share": share["id"] })));
        Ok(self.share_view(&share))
    }

    pub fn update_share(&self, share_id: &str, payload: &Value) -> Result<Value, String> {
        let Some(share) = self.state.get_share(share_id) else {
            return Err("共享不存在".to_string());
        };
        let raw_path = payload
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| share.get("path").and_then(|v| v.as_str()).unwrap_or(""));
        let target = self.validate_share_path(raw_path, false)?;
        let name_raw = payload.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        let name = if name_raw.is_empty() {
            share.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string()
        } else {
            name_raw.to_string()
        };
        let updated = self
            .state
            .update_share(
                share_id,
                &json!({
                    "name": name,
                    "path": target.to_string_lossy(),
                    "allowDelete": payload.get("allowDelete").and_then(|v| v.as_bool()).unwrap_or_else(|| share.get("allowDelete").and_then(|v| v.as_bool()).unwrap_or(false)),
                    "allowMkdir": payload.get("allowMkdir").and_then(|v| v.as_bool()).unwrap_or_else(|| share.get("allowMkdir").and_then(|v| v.as_bool()).unwrap_or(true)),
                    "protectLocal": payload.get("protectLocal").and_then(|v| v.as_bool()).unwrap_or_else(|| share.get("protectLocal").and_then(|v| v.as_bool()).unwrap_or(true))
                }),
            )
            .ok_or_else(|| "共享不存在".to_string())?;
        self.log_with("ok", &format!("已更新共享：{}", name), Some(json!({ "share": share_id })));
        Ok(self.share_view(&updated))
    }

    pub fn delete_share(&self, share_id: &str) -> Result<(), String> {
        if !self.state.remove_share(share_id) {
            return Err("共享不存在".to_string());
        }
        self.log_with("info", "已删除共享", Some(json!({ "share": share_id })));
        Ok(())
    }

    pub fn rotate_share(&self, share_id: &str) -> Result<Value, String> {
        let share = self.state.rotate_share(share_id).ok_or_else(|| "共享不存在".to_string())?;
        self.log_with("info", "已重置共享码，旧共享码立即失效", Some(json!({ "share": share_id })));
        Ok(self.share_view(&share))
    }

    /* ----------------------------------------------------------------- links */

    fn normalize_excludes(value: Option<&Value>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        match value {
            Some(Value::Array(list)) => {
                for item in list {
                    let s = item.as_str().unwrap_or("").trim().to_string();
                    if !s.is_empty() && !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
            Some(Value::String(text)) => {
                for item in text.split(|c| c == ',' || c == ';' || c == '\n') {
                    let s = item.trim().to_string();
                    if !s.is_empty() && !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
            _ => {}
        }
        out
    }

    pub async fn create_link(self: &Arc<Self>, payload: &Value) -> Result<Value, String> {
        let raw_host = payload.get("host").and_then(|v| v.as_str()).unwrap_or("");
        let (host, host_port) = parse_host_input(raw_host);
        if host.is_empty() {
            return Err("请填写设备地址".to_string());
        }
        let raw_code = payload.get("pair").and_then(|v| v.as_str()).unwrap_or("");
        if !is_valid_short_code(raw_code) {
            return Err("请输入 8 位共享码（XXXX-XXXX）".to_string());
        }
        let port = host_port
            .or_else(|| payload.get("port").and_then(|v| v.as_u64()).map(|v| v as u16))
            .unwrap_or(crate::state::DEFAULT_PORT);
        let code = normalize_short_code(raw_code);
        let resolved = resolve_share(&host, port, &code, 5000)
            .await
            .map_err(|e| format!("连接失败：{}：{}", format_host_port(&host, port), e))?;
        let share_id = resolved.get("shareId").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let token = resolved.get("token").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if share_id.is_empty() || token.is_empty() {
            return Err("共享码解析失败".to_string());
        }
        let share_name = resolved
            .get("share")
            .and_then(|v| v.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("远端共享")
            .to_string();
        let perms = resolved.get("perms").cloned().unwrap_or(json!({}));

        let raw_local = payload.get("localDir").and_then(|v| v.as_str()).unwrap_or("").trim();
        if raw_local.is_empty() {
            return Err("请选择要发送的文件夹".to_string());
        }
        let local_dir = std::path::absolute(raw_local).map_err(|e| format!("无法创建本地文件夹：{}", e))?;
        if local_dir.parent().is_none() {
            return Err("不能使用磁盘根目录".to_string());
        }
        if is_inside(&local_dir, self.state.data_dir()) || is_inside(self.state.data_dir(), &local_dir) {
            return Err("不能使用程序数据目录".to_string());
        }
        std::fs::create_dir_all(&local_dir).map_err(|e| format!("无法创建本地文件夹：{}", e))?;
        if !local_dir.is_dir() {
            return Err("本地路径不是文件夹".to_string());
        }
        let remote_subdir = normalize_rel(payload.get("remoteSubdir").and_then(|v| v.as_str()).unwrap_or(""))?;
        let excludes = Self::normalize_excludes(payload.get("excludes"));
        let name_raw = payload.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        let name = if name_raw.is_empty() { format!("同步到 {}", share_name) } else { name_raw.to_string() };
        let link = self.state.add_link(&json!({
            "name": name,
            "host": host,
            "port": port,
            "shareId": share_id,
            "token": token,
            "localDir": local_dir.to_string_lossy(),
            "remoteSubdir": remote_subdir,
            "mirrorDelete": payload.get("mirrorDelete").and_then(|v| v.as_bool()).unwrap_or(false),
            "excludes": excludes
        }));
        if perms.get("mkdir").and_then(|v| v.as_bool()) == Some(false) {
            self.log_with("warn", "对方共享未开启新建文件夹权限，新增子文件夹将无法同步", Some(json!({ "link": link["id"] })));
        }
        if link.get("mirrorDelete").and_then(|v| v.as_bool()) == Some(true) && perms.get("delete").and_then(|v| v.as_bool()) == Some(false) {
            self.log_with("warn", "对方共享未开启删除权限，镜像删除不会生效", Some(json!({ "link": link["id"] })));
        }
        let link_id = link.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        self.start_link(&link_id);
        self.log_with(
            "ok",
            &format!(
                "新建同步：{} → {}/{}",
                local_dir.display(),
                format_host_port(link.get("host").and_then(|v| v.as_str()).unwrap_or(""), port),
                if remote_subdir.is_empty() { "." } else { &remote_subdir }
            ),
            Some(json!({ "link": link_id })),
        );
        Ok(link)
    }

    pub fn update_link(self: &Arc<Self>, link_id: &str, payload: &Value) -> Result<Value, String> {
        let Some(link) = self.state.get_link(link_id) else {
            return Err("同步不存在".to_string());
        };
        let raw_local = payload
            .get("localDir")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| link.get("localDir").and_then(|v| v.as_str()).unwrap_or(""));
        let local_dir = std::path::absolute(raw_local.trim()).map_err(|e| format!("无法使用该文件夹：{}", e))?;
        if local_dir.parent().is_none() {
            return Err("不能使用磁盘根目录".to_string());
        }
        if is_inside(&local_dir, self.state.data_dir()) || is_inside(self.state.data_dir(), &local_dir) {
            return Err("不能使用程序数据目录".to_string());
        }
        std::fs::create_dir_all(&local_dir).map_err(|e| format!("无法使用该文件夹：{}", e))?;
        if !local_dir.is_dir() {
            return Err("该路径不是文件夹".to_string());
        }
        let remote_subdir = normalize_rel(
            payload
                .get("remoteSubdir")
                .and_then(|v| v.as_str())
                .or_else(|| link.get("remoteSubdir").and_then(|v| v.as_str()))
                .unwrap_or(""),
        )?;
        let name_raw = payload.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        let name = if name_raw.is_empty() {
            crate::paths::file_name_of(&local_dir)
        } else {
            name_raw.to_string()
        };
        let excludes = if let Some(value) = payload.get("excludes") {
            json!(Self::normalize_excludes(Some(value)))
        } else {
            link.get("excludes").cloned().unwrap_or(json!([]))
        };
        let updated = self
            .state
            .update_link(
                link_id,
                &json!({
                    "name": name,
                    "localDir": local_dir.to_string_lossy(),
                    "remoteSubdir": remote_subdir,
                    "mirrorDelete": payload.get("mirrorDelete").and_then(|v| v.as_bool()).unwrap_or_else(|| link.get("mirrorDelete").and_then(|v| v.as_bool()).unwrap_or(false)),
                    "excludes": excludes
                }),
            )
            .ok_or_else(|| "同步不存在".to_string())?;
        self.restart_link(link_id);
        if updated.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true) {
            self.state.set_link_status(link_id, "connecting", None);
        }
        self.log_with("ok", &format!("已更新任务：{}", updated.get("name").and_then(|v| v.as_str()).unwrap_or("")), Some(json!({ "link": link_id })));
        Ok(updated)
    }

    pub fn toggle_link(self: &Arc<Self>, link_id: &str, enabled: bool) -> Result<Value, String> {
        let link = self.state.update_link(link_id, &json!({ "enabled": enabled })).ok_or_else(|| "同步不存在".to_string())?;
        if enabled {
            self.state.set_link_status(link_id, "connecting", None);
            self.start_link(link_id);
        } else {
            self.stop_link(link_id);
            self.state.set_link_status(link_id, "idle", None);
        }
        Ok(link)
    }

    pub fn delete_link(&self, link_id: &str) -> Result<(), String> {
        self.stop_link(link_id);
        if !self.state.remove_link(link_id) {
            return Err("同步不存在".to_string());
        }
        let _ = std::fs::remove_file(self.state.data_dir().join(format!("link-index-{}.json", link_id)));
        self.log_with("info", "已删除同步", Some(json!({ "link": link_id })));
        Ok(())
    }

    pub fn sync_link(self: &Arc<Self>, link_id: &str) -> Result<(), String> {
        if self.state.get_link(link_id).is_none() {
            return Err("同步不存在".to_string());
        }
        self.restart_link(link_id);
        self.state.set_link_status(link_id, "connecting", None);
        Ok(())
    }

    pub async fn test_link(&self, link_id: &str) -> Result<Value, String> {
        let link = self.state.get_link(link_id).ok_or_else(|| "同步不存在".to_string())?;
        let peer = Peer::new(
            link.get("host").and_then(|v| v.as_str()).unwrap_or(""),
            link.get("port").and_then(|v| v.as_u64()).unwrap_or(8787) as u16,
            link.get("shareId").and_then(|v| v.as_str()).unwrap_or(""),
            link.get("token").and_then(|v| v.as_str()).unwrap_or(""),
            5000,
            &self.state.node_name(),
        );
        peer.ping().await.map_err(|e| format!("连接失败：{}", e.message))
    }

    pub async fn mkdir_remote(&self, link_id: &str, rel_text: &str) -> Result<String, String> {
        let link = self.state.get_link(link_id).ok_or_else(|| "同步不存在".to_string())?;
        let rel = normalize_rel(rel_text)?;
        if rel.is_empty() {
            return Err("请填写文件夹名".to_string());
        }
        let target = crate::paths::join_rel(link.get("remoteSubdir").and_then(|v| v.as_str()).unwrap_or(""), &rel);
        let peer = Peer::new(
            link.get("host").and_then(|v| v.as_str()).unwrap_or(""),
            link.get("port").and_then(|v| v.as_u64()).unwrap_or(8787) as u16,
            link.get("shareId").and_then(|v| v.as_str()).unwrap_or(""),
            link.get("token").and_then(|v| v.as_str()).unwrap_or(""),
            10000,
            &self.state.node_name(),
        );
        peer.mkdir(&target).await.map_err(|e| format!("创建失败：{}", e.message))?;
        self.log_with("ok", &format!("已在对方新建文件夹：{}", target), Some(json!({ "link": link_id })));
        Ok(target)
    }

    /* ---------------------------------------------------------------- workers */

    pub fn start_link(self: &Arc<Self>, link_id: &str) {
        let link = self.state.get_link(link_id);
        let Some(link) = link else { return };
        if !link.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true) {
            return;
        }
        let mut workers = self.workers.lock().unwrap();
        if workers.contains_key(link_id) {
            return;
        }
        let svc = self.clone();
        let id = link_id.to_string();
        let handle = tokio::spawn(async move {
            watcher::run_worker(svc, id).await;
        });
        workers.insert(link_id.to_string(), handle);
    }

    pub fn stop_link(&self, link_id: &str) {
        if let Some(handle) = self.workers.lock().unwrap().remove(link_id) {
            handle.abort();
        }
    }

    pub fn restart_link(self: &Arc<Self>, link_id: &str) {
        self.stop_link(link_id);
        self.start_link(link_id);
    }

    pub fn start_enabled_links(self: &Arc<Self>) {
        for link in self.state.links() {
            if link.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true) {
                if let Some(id) = link.get("id").and_then(|v| v.as_str()) {
                    self.start_link(id);
                }
            }
        }
    }

    pub fn restart_all_links(self: &Arc<Self>) {
        for link in self.state.links() {
            if let Some(id) = link.get("id").and_then(|v| v.as_str()) {
                self.restart_link(id);
            }
        }
    }

}

#[allow(dead_code)]
pub fn validate_share_dir(data_dir: &Path, root: &str, rel: &str) -> Result<PathBuf, String> {
    let _ = data_dir;
    safe_join(Path::new(root), rel)
}

#[allow(dead_code)]
pub fn unused_token() -> String {
    new_token()
}
