use crate::client::Peer;
use crate::paths::{is_excluded, join_rel};
use crate::service::Service;
use crate::util::{format_host_port, human_size};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const SCAN_INTERVAL_MS: u64 = 900;
const STABILITY_PASSES: u32 = 2;
const MTIME_TOLERANCE: i64 = 1500;

#[derive(Clone, Copy, Debug)]
struct Meta {
    size: u64,
    mtime: i64,
}

fn same_meta(a: Meta, b: Meta) -> bool {
    a.size == b.size && (a.mtime - b.mtime).abs() < 2
}

struct ScanResult {
    dirs: HashSet<String>,
    files: HashMap<String, Meta>,
}

fn scan_dir(root: &Path, patterns: &[String]) -> Result<ScanResult, String> {
    if !root.is_dir() {
        return Err(format!("本地文件夹不存在：{}", root.display()));
    }
    let mut dirs = HashSet::new();
    let mut files = HashMap::new();
    let walker = walkdir::WalkDir::new(root).follow_links(false).into_iter();
    for entry in walker.filter_entry(|e| !e.file_name().to_string_lossy().starts_with(".handoff-")) {
        let Ok(entry) = entry else { continue };
        if entry.depth() == 0 {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if rel.is_empty() || is_excluded(&rel, patterns) {
            continue;
        }
        let ft = entry.file_type();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            dirs.insert(rel);
        } else if ft.is_file() {
            if let Ok(meta) = entry.metadata() {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                files.insert(rel, Meta { size: meta.len(), mtime });
            }
        }
    }
    Ok(ScanResult { dirs, files })
}

struct IndexData {
    root: String,
    files: HashMap<String, Meta>,
    dirs: HashSet<String>,
}

fn index_file(data_dir: &Path, link_id: &str) -> PathBuf {
    data_dir.join(format!("link-index-{}.json", link_id))
}

fn load_index(data_dir: &Path, link_id: &str, root: &str) -> IndexData {
    let empty = IndexData {
        root: root.to_string(),
        files: HashMap::new(),
        dirs: HashSet::new(),
    };
    let Ok(raw) = fs::read_to_string(index_file(data_dir, link_id)) else { return empty };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else { return empty };
    if value.get("root").and_then(|v| v.as_str()) != Some(root) {
        return empty;
    }
    let mut files = HashMap::new();
    if let Some(map) = value.get("files").and_then(|v| v.as_object()) {
        for (rel, meta) in map {
            if let Some(arr) = meta.as_array() {
                let size = arr.first().and_then(|v| v.as_u64()).unwrap_or(0);
                let mtime = arr.get(1).and_then(|v| v.as_i64()).unwrap_or(0);
                files.insert(rel.clone(), Meta { size, mtime });
            }
        }
    }
    let dirs = value
        .get("dirs")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    IndexData { root: root.to_string(), files, dirs }
}

fn save_index(data_dir: &Path, link_id: &str, index: &IndexData) {
    let mut files = serde_json::Map::new();
    for (rel, meta) in &index.files {
        files.insert(rel.clone(), json!([meta.size, meta.mtime]));
    }
    let dirs: Vec<String> = index.dirs.iter().cloned().collect();
    let payload = json!({ "root": index.root, "files": files, "dirs": dirs });
    let target = index_file(data_dir, link_id);
    let tmp = target.with_extension("json.tmp");
    if let Ok(text) = serde_json::to_string(&payload) {
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::rename(&tmp, &target);
        }
    }
}

fn detect_renames(synced: &HashMap<String, Meta>, files: &HashMap<String, Meta>) -> Vec<(String, String)> {
    let removed: Vec<&String> = synced.keys().filter(|k| !files.contains_key(*k)).collect();
    let added: Vec<&String> = files.keys().filter(|k| !synced.contains_key(*k)).collect();
    if removed.is_empty() || added.is_empty() {
        return Vec::new();
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut used_old: HashSet<String> = HashSet::new();
    let mut used_new: HashSet<String> = HashSet::new();
    let mut removed_by_sig: HashMap<(u64, i64), Vec<String>> = HashMap::new();
    for rel in removed {
        if let Some(meta) = synced.get(rel) {
            removed_by_sig.entry((meta.size, meta.mtime)).or_default().push(rel.clone());
        }
    }
    let mut added_by_sig: HashMap<(u64, i64), Vec<String>> = HashMap::new();
    for rel in added {
        if let Some(meta) = files.get(rel) {
            added_by_sig.entry((meta.size, meta.mtime)).or_default().push(rel.clone());
        }
    }
    for (key, olds) in removed_by_sig {
        if olds.len() != 1 {
            continue;
        }
        if let Some(next) = added_by_sig.get(&key) {
            if next.len() == 1 && !used_old.contains(&olds[0]) && !used_new.contains(&next[0]) {
                pairs.push((olds[0].clone(), next[0].clone()));
                used_old.insert(olds[0].clone());
                used_new.insert(next[0].clone());
            }
        }
    }
    pairs
}

fn log(service: &Service, link_id: &str, level: &str, message: &str) {
    service.log_with(level, message, Some(json!({ "link": link_id })));
}

fn set_status(service: &Service, link_id: &str, status: &str, error: Option<&str>) {
    service.state.set_link_status(link_id, status, error);
}

pub async fn run_worker(service: Arc<Service>, link_id: String) {
    let result = run_inner(&service, &link_id).await;
    if let Err(error) = result {
        log(&service, &link_id, "error", &format!("同步异常：{}", error));
        set_status(&service, &link_id, "error", Some(&error));
    } else {
        let link = service.state.get_link(&link_id);
        let failed = link
            .as_ref()
            .and_then(|l| l.get("status"))
            .and_then(|s| s.get("state"))
            .and_then(|s| s.as_str())
            == Some("error");
        if link.is_some() && !failed {
            set_status(&service, &link_id, "idle", None);
        }
    }
}

async fn run_inner(service: &Service, link_id: &str) -> Result<(), String> {
    let Some(link) = service.state.get_link(link_id) else { return Ok(()) };
    if !link.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true) {
        return Ok(());
    }
    set_status(service, link_id, "connecting", None);
    let host = link.get("host").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let port = link.get("port").and_then(|v| v.as_u64()).unwrap_or(8787) as u16;
    let share_id = link.get("shareId").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let token = link.get("token").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let local_dir = link.get("localDir").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let root = PathBuf::from(&local_dir);
    log(service, link_id, "info", &format!("开始同步 {} → {}", local_dir, format_host_port(&host, port)));

    let mut last_warn = String::new();
    let mut last_warn_at = std::time::Instant::now() - Duration::from_secs(60);
    let mut warn = |message: String| {
        let now = std::time::Instant::now();
        if message == last_warn && now.duration_since(last_warn_at) < Duration::from_secs(30) {
            return;
        }
        last_warn = message.clone();
        last_warn_at = now;
        log(service, link_id, "warn", &message);
    };

    let peer = Peer::new(&host, port, &share_id, &token, 30000, &service.state.node_name());

    let mut remote: Option<HashMap<String, (u64, i64)>> = None;
    match peer.manifest().await {
        Ok((files, truncated)) => {
            log(
                service,
                link_id,
                "info",
                &format!(
                    "对方已有 {} 个文件{}",
                    files.len(),
                    if truncated { "（清单超出上限，仅比对前部）" } else { "" }
                ),
            );
            if !truncated {
                remote = Some(files);
            }
        }
        Err(error) => {
            log(service, link_id, "warn", &format!("读取对方文件失败，跳过远端比对：{}", error));
        }
    }

    let loaded = load_index(service.state.data_dir(), link_id, &local_dir);
    let mut synced = loaded.files;
    let mut synced_dirs = loaded.dirs;

    if let Some(remote_files) = &remote {
        let prefix = link.get("remoteSubdir").and_then(|v| v.as_str()).unwrap_or("").to_string();
        synced.retain(|rel, meta| {
            let remote_rel = join_rel(&prefix, rel);
            match remote_files.get(&remote_rel) {
                Some((size, mtime)) => *size == meta.size && (*mtime - meta.mtime).abs() < MTIME_TOLERANCE,
                None => false,
            }
        });
    }

    let mut pending: HashMap<String, (Meta, u32)> = HashMap::new();
    let mut known_dirs: HashSet<String> = synced_dirs.clone();

    loop {
        let Some(current) = service.state.get_link(link_id) else { break };
        if !current.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true) {
            break;
        }
        let current_dir = current.get("localDir").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let current_root = PathBuf::from(&current_dir);
        let remote_subdir = current.get("remoteSubdir").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mirror_delete = current.get("mirrorDelete").and_then(|v| v.as_bool()).unwrap_or(false);
        let mut patterns: Vec<String> = Vec::new();
        if let Some(excludes) = current.get("excludes").and_then(|v| v.as_array()) {
            for item in excludes {
                let s = item.as_str().unwrap_or("").trim().to_string();
                if !s.is_empty() {
                    patterns.push(s);
                }
            }
        }

        let scan = match scan_dir(&current_root, &patterns) {
            Ok(v) => v,
            Err(error) => {
                set_status(service, link_id, "error", Some(&error));
                warn(format!("扫描失败：{}", error));
                tokio::time::sleep(Duration::from_millis(5000)).await;
                continue;
            }
        };

        let mut new_dirs: Vec<&String> = scan.dirs.iter().filter(|d| !known_dirs.contains(*d)).collect();
        new_dirs.sort_by_key(|d| d.split('/').count());
        for dir in new_dirs {
            match peer.mkdir(&join_rel(&remote_subdir, dir)).await {
                Ok(_) => {
                    known_dirs.insert(dir.clone());
                }
                Err(error) => warn(format!("创建远端文件夹失败 {}：{}", dir, error)),
            }
        }

        for (old_rel, new_rel) in detect_renames(&synced, &scan.files) {
            let previous = synced.get(&old_rel).copied();
            match peer
                .rename(&join_rel(&remote_subdir, &old_rel), &join_rel(&remote_subdir, &new_rel))
                .await
            {
                Ok(_) => {
                    synced.remove(&old_rel);
                    if let Some(meta) = previous {
                        synced.insert(new_rel.clone(), meta);
                    }
                    pending.remove(&old_rel);
                    pending.remove(&new_rel);
                    log(service, link_id, "info", &format!("已重命名 {} → {}", old_rel, new_rel));
                }
                Err(error) => warn(format!("重命名失败 {} → {}：{}", old_rel, new_rel, error)),
            }
        }

        let mut next_synced: HashMap<String, Meta> = HashMap::new();
        let mut sent: u32 = 0;
        let mut failures: u32 = 0;
        let mut failed = false;
        let mut sorted_files: Vec<String> = scan.files.keys().cloned().collect();
        sorted_files.sort();

        for rel in &sorted_files {
            let meta = scan.files[rel];
            let remote_rel = join_rel(&remote_subdir, rel);
            if let Some(old) = synced.get(rel) {
                if same_meta(*old, meta) {
                    next_synced.insert(rel.clone(), meta);
                    pending.remove(rel);
                    continue;
                }
            }
            if let Some(remote_files) = &remote {
                if let Some((size, mtime)) = remote_files.get(&remote_rel) {
                    if *size == meta.size && (*mtime - meta.mtime).abs() < MTIME_TOLERANCE {
                        next_synced.insert(rel.clone(), meta);
                        pending.remove(rel);
                        continue;
                    }
                }
            }
            let count = pending
                .get(rel)
                .map(|(prev, count)| if same_meta(*prev, meta) { count + 1 } else { 1 })
                .unwrap_or(1);
            pending.insert(rel.clone(), (meta, count));
            if count < STABILITY_PASSES {
                continue;
            }
            let local_path = current_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            match peer.upload(&remote_rel, &local_path).await {
                Ok(result) => {
                    if let Some(conflict) = result.get("conflict").and_then(|v| v.as_str()) {
                        if conflict == "merged" {
                            log(service, link_id, "warn", &format!("对方保留了本地修改，{} 已自动合并（远端版本已另存）", remote_rel));
                        } else {
                            log(service, link_id, "warn", &format!("对方保留了本地修改，{} 的远端版本已另存为冲突副本", remote_rel));
                        }
                    }
                }
                Err(error) => {
                    failures += 1;
                    failed = true;
                    pending.insert(rel.clone(), (meta, 0));
                    set_status(service, link_id, "error", Some(&error.message));
                    warn(format!("发送 {} 失败：{}", rel, error.message));
                    if failures >= 3 {
                        break;
                    }
                    continue;
                }
            }
            next_synced.insert(rel.clone(), meta);
            pending.remove(rel);
            sent += 1;
            service.state.touch_link(link_id, meta.size);
            if sent <= 10 || sent % 100 == 0 {
                log(service, link_id, "ok", &format!("已发送 {}（{}）", remote_rel, human_size(meta.size)));
            }
        }

        remote = None;
        pending.retain(|k, _| scan.files.contains_key(k));

        let mut next_dirs: HashSet<String> = scan.dirs.clone();
        if mirror_delete && !synced.is_empty() {
            let gone: Vec<String> = synced.keys().filter(|k| !scan.files.contains_key(*k)).cloned().collect();
            let limit = std::cmp::max(20, synced.len() / 2);
            if gone.is_empty() {
                // 没有需要删除的文件
            } else if scan.files.is_empty() {
                for rel in &gone {
                    if let Some(meta) = synced.get(rel) {
                        next_synced.insert(rel.clone(), *meta);
                    }
                }
                warn("本地文件夹已空，本轮不删除对方文件；确认要清空请分批删除".to_string());
            } else if gone.len() > limit {
                for rel in &gone {
                    if let Some(meta) = synced.get(rel) {
                        next_synced.insert(rel.clone(), *meta);
                    }
                }
                warn(format!("本地一次减少 {} 个文件，超过单轮上限 {}，本轮跳过同步删除；分批删除可全部同步", gone.len(), limit));
            } else {
                let mut removed = 0;
                for rel in &gone {
                    match peer.delete_file(&join_rel(&remote_subdir, rel)).await {
                        Ok(_) => removed += 1,
                        Err(error) => {
                            if let Some(meta) = synced.get(rel) {
                                next_synced.insert(rel.clone(), *meta);
                            }
                            warn(format!("删除远端文件失败 {}：{}", rel, error.message));
                        }
                    }
                }
                if removed > 0 {
                    log(service, link_id, "info", &format!("已同步删除 {} 个远端文件", removed));
                }
            }
        }

        if mirror_delete && !synced_dirs.is_empty() {
            let pending_dirs: Vec<String> = synced_dirs.iter().filter(|d| !scan.dirs.contains(*d)).cloned().collect();
            if !pending_dirs.is_empty() {
                let dir_limit = std::cmp::max(20, synced_dirs.len() / 2);
                if pending_dirs.len() > dir_limit {
                    for dir in &pending_dirs {
                        next_dirs.insert(dir.clone());
                    }
                    warn(format!("本地一次减少 {} 个文件夹，超过单轮上限 {}，本轮跳过同步删除", pending_dirs.len(), dir_limit));
                } else {
                    let mut list = pending_dirs;
                    list.sort_by_key(|d| std::cmp::Reverse(d.split('/').count()));
                    let mut removed_dirs = 0;
                    for dir in &list {
                        match peer.rmdir(&join_rel(&remote_subdir, dir)).await {
                            Ok(_) => removed_dirs += 1,
                            Err(error) => {
                                next_dirs.insert(dir.clone());
                                warn(format!("删除远端文件夹失败：{}", error.message));
                            }
                        }
                    }
                    if removed_dirs > 0 {
                        log(service, link_id, "info", &format!("已同步删除 {} 个远端文件夹", removed_dirs));
                    }
                }
            }
        }

        synced = next_synced;
        synced_dirs = next_dirs;
        save_index(
            service.state.data_dir(),
            link_id,
            &IndexData { root: local_dir.clone(), files: synced.clone(), dirs: synced_dirs.clone() },
        );
        if !failed {
            set_status(service, link_id, "watching", None);
        }
        if sent > 10 {
            log(service, link_id, "info", &format!("本轮共发送 {} 个文件", sent));
        }
        tokio::time::sleep(Duration::from_millis(if failed { 5000 } else { SCAN_INTERVAL_MS })).await;
    }

    log(service, link_id, "info", "同步已停止");
    Ok(())
}
