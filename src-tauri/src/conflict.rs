use crate::util::{new_id, now_iso, sha256_file};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub struct ConflictStore {
    pub data_dir: PathBuf,
}

impl ConflictStore {
    pub fn new(data_dir: &Path) -> Self {
        let _ = fs::create_dir_all(data_dir.join("baselines"));
        let _ = fs::create_dir_all(data_dir.join("conflicts"));
        Self { data_dir: data_dir.to_path_buf() }
    }

    fn baseline_file(&self, share_id: &str) -> PathBuf {
        self.data_dir.join("baselines").join(format!("{}.json", share_id))
    }

    pub fn load_baselines(&self, share_id: &str) -> HashMap<String, String> {
        let mut map = HashMap::new();
        if let Ok(raw) = fs::read_to_string(self.baseline_file(share_id)) {
            if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                if let Some(files) = value.get("files").and_then(|v| v.as_object()) {
                    for (k, v) in files {
                        if let Some(hash) = v.as_str() {
                            map.insert(k.clone(), hash.to_string());
                        }
                    }
                }
            }
        }
        map
    }

    fn save_baselines(&self, share_id: &str, map: &HashMap<String, String>) {
        let payload = json!({ "files": map });
        let file = self.baseline_file(share_id);
        let tmp = file.with_extension("json.tmp");
        if let Ok(text) = serde_json::to_string_pretty(&payload) {
            if fs::write(&tmp, text).is_ok() {
                let _ = fs::rename(&tmp, &file);
            }
        }
    }

    pub fn get_baseline(&self, share_id: &str, rel: &str) -> Option<String> {
        self.load_baselines(share_id).get(rel).cloned()
    }

    pub fn set_baseline(&self, share_id: &str, rel: &str, hash: &str) {
        let mut map = self.load_baselines(share_id);
        map.insert(rel.to_string(), hash.to_string());
        self.save_baselines(share_id, &map);
    }

    pub fn remove_baseline(&self, share_id: &str, rel: &str) {
        let mut map = self.load_baselines(share_id);
        if map.remove(rel).is_some() {
            self.save_baselines(share_id, &map);
        }
    }

    /// 把远端冲突版本另存到 conflicts/<shareId>/<时间>-<随机>/<rel>，返回完整路径。
    pub fn stash_conflict(&self, share_id: &str, rel: &str, source: &Path) -> Result<String, String> {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let dir_name = format!("{}-{}", stamp, &new_id("c")[2..]);
        let base = self.data_dir.join("conflicts").join(share_id).join(dir_name);
        let target = base.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::copy(source, &target).map_err(|e| e.to_string())?;
        Ok(target.to_string_lossy().to_string())
    }
}

pub fn is_addlog_data(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name == "log-data.json"
}

fn newer(left: Option<&Value>, right: Option<&Value>) -> bool {
    let a = left.and_then(|v| v.get("updatedAt")).and_then(|v| v.as_str()).unwrap_or("");
    let b = right.and_then(|v| v.get("updatedAt")).and_then(|v| v.as_str()).unwrap_or("");
    b > a
}

fn merge_collection(local: &[Value], remote: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for item in local {
        let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !id.is_empty() {
            if index.contains_key(&id) {
                continue;
            }
            index.insert(id, out.len());
        }
        out.push(item.clone());
    }
    for item in remote {
        let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if id.is_empty() {
            out.push(item.clone());
            continue;
        }
        if let Some(pos) = index.get(&id).copied() {
            if newer(Some(&out[pos]), Some(item)) || (out[pos].get("updatedAt").is_none() && item.get("updatedAt").is_some()) {
                // 旧版 Add-Log 没有 author 字段时不要用空值覆盖已有字段
                let mut merged = item.clone();
                if let (Some(old_obj), Some(new_obj)) = (out[pos].as_object(), merged.as_object_mut()) {
                    for (k, v) in old_obj {
                        if !new_obj.contains_key(k) {
                            new_obj.insert(k.clone(), v.clone());
                        } else if let Some(s) = v.as_str() {
                            if !s.is_empty() && new_obj.get(k).and_then(|x| x.as_str()) == Some("") {
                                new_obj.insert(k.clone(), json!(s));
                            }
                        }
                    }
                }
                out[pos] = merged;
            }
        } else {
            index.insert(id, out.len());
            out.push(item.clone());
        }
    }
    out
}

/// 与 Handoff 的 log-data.json 合并规则保持一致：按 id 合并，同一 id 取 updatedAt 较新者。
pub fn merge_addlog_stores(local: &Value, remote: &Value) -> Value {
    let mut out = local.as_object().cloned().unwrap_or_default();
    for key in ["members", "entries", "violations"] {
        let local_list = local.get(key).and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let remote_list = remote.get(key).and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let merged = merge_collection(&local_list, &remote_list);
        out.insert(key.to_string(), Value::Array(merged));
    }
    let local_schema = local.get("schema").and_then(|v| v.as_u64()).unwrap_or(3);
    let remote_schema = remote.get("schema").and_then(|v| v.as_u64()).unwrap_or(3);
    out.insert("schema".to_string(), json!(local_schema.max(remote_schema)));
    let local_updated = local.get("updatedAt").and_then(|v| v.as_str()).unwrap_or("");
    let remote_updated = remote.get("updatedAt").and_then(|v| v.as_str()).unwrap_or("");
    out.insert("updatedAt".to_string(), json!(if remote_updated > local_updated { remote_updated } else { local_updated }));
    for key in ["name", "site"] {
        if let Some(v) = local.get(key).or_else(|| remote.get(key)) {
            out.insert(key.to_string(), v.clone());
        }
    }
    Value::Object(out)
}

#[allow(dead_code)]
pub fn backup_conflict_bytes(store: &ConflictStore, share_id: &str, rel: &str, tmp: &Path) -> Option<String> {
    store.stash_conflict(share_id, rel, tmp).ok()
}

#[allow(dead_code)]
pub fn hashes_equal(a: &Path, b: &Path) -> bool {
    match (sha256_file(a), sha256_file(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

#[allow(dead_code)]
pub fn iso_now() -> String {
    now_iso()
}
