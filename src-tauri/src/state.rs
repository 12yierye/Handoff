use crate::util::{format_short_code, hostname_string, new_id, new_short_code, new_token, normalize_short_code, now_iso};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const DEFAULT_PORT: u16 = 8787;

pub struct State {
    pub data_dir: PathBuf,
    pub file: PathBuf,
    inner: Mutex<Value>,
}

fn as_array_mut<'a>(value: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    if !value.get(key).map(|v| v.is_array()).unwrap_or(false) {
        value[key] = json!([]);
    }
    value[key].as_array_mut().unwrap()
}

impl State {
    pub fn new(data_dir: &Path) -> Self {
        let _ = fs::create_dir_all(data_dir);
        let file = data_dir.join("config.json");
        let mut data = load_config(&file);
        normalize_config(&mut data);
        let state = Self {
            data_dir: data_dir.to_path_buf(),
            file,
            inner: Mutex::new(data),
        };
        state.save();
        state
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Value> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn save(&self) {
        let data = self.lock().clone();
        let payload = serde_json::to_string_pretty(&data).unwrap_or_else(|_| "{}".to_string());
        let tmp = self.file.with_extension("json.tmp");
        if fs::write(&tmp, payload).is_ok() {
            let _ = fs::rename(&tmp, &self.file);
        }
    }

    pub fn snapshot(&self) -> Value {
        self.lock().clone()
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn node_name(&self) -> String {
        self.lock().get("nodeName").and_then(|v| v.as_str()).unwrap_or("Handoff").to_string()
    }

    pub fn port(&self) -> u16 {
        self.lock().get("port").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_PORT as u64) as u16
    }

    pub fn set_port(&self, port: u16) {
        let mut data = self.lock();
        data["port"] = json!(port);
    }

    pub fn settings_view(&self) -> Value {
        let data = self.lock();
        let mut settings = data.get("settings").cloned().unwrap_or_else(|| json!({}));
        if let Some(obj) = settings.as_object_mut() {
            obj.insert("nodeName".to_string(), json!(data.get("nodeName").cloned().unwrap_or(json!("Handoff"))));
        }
        settings
    }

    pub fn update_settings(&self, fields: &Value) -> Result<Value, String> {
        let mut data = self.lock();
        let current_theme = data["settings"].get("theme").and_then(|v| v.as_str()).unwrap_or("dark").to_string();
        let current_close = data["settings"].get("closeAction").and_then(|v| v.as_str()).unwrap_or("tray").to_string();
        if let Some(theme) = fields.get("theme") {
            let theme = theme.as_str().unwrap_or("");
            if !["dark", "light", "system"].contains(&theme) {
                return Err("主题设置无效".to_string());
            }
            data["settings"]["theme"] = json!(theme);
        } else {
            data["settings"]["theme"] = json!(current_theme);
        }
        if let Some(close) = fields.get("closeAction") {
            let close = close.as_str().unwrap_or("");
            if !["tray", "quit"].contains(&close) {
                return Err("关闭行为设置无效".to_string());
            }
            data["settings"]["closeAction"] = json!(close);
        } else {
            data["settings"]["closeAction"] = json!(current_close);
        }
        if let Some(tip) = fields.get("trayTipDismissed") {
            data["settings"]["trayTipDismissed"] = json!(tip.as_bool().unwrap_or(false));
        }
        if let Some(node) = fields.get("nodeName") {
            let raw = node.as_str().unwrap_or("").trim().to_string();
            let name = if raw.is_empty() { hostname_string() } else { raw };
            if name.chars().count() > 32 {
                return Err("设备名称不能超过 32 个字".to_string());
            }
            data["nodeName"] = json!(name);
        }
        if let Some(update) = fields.get("update") {
            let mut mirrors: Vec<String> = Vec::new();
            if let Some(list) = update.get("mirrors").and_then(|v| v.as_array()) {
                for item in list {
                    let s = item.as_str().unwrap_or("").trim().trim_end_matches('/').to_string();
                    if !s.is_empty() && !mirrors.contains(&s) {
                        mirrors.push(s);
                    }
                }
            }
            let proxy = update.get("proxy").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            data["settings"]["update"] = json!({ "mirrors": mirrors, "proxy": proxy });
        }
        drop(data);
        self.save();
        Ok(self.settings_view())
    }

    pub fn get_share(&self, share_id: &str) -> Option<Value> {
        self.lock()
            .get("shares")
            .and_then(|v| v.as_array())
            .and_then(|list| list.iter().find(|s| s.get("id").and_then(|v| v.as_str()) == Some(share_id)).cloned())
    }

    pub fn find_share_by_code(&self, code: &str) -> Option<Value> {
        let clean = normalize_short_code(code);
        self.lock()
            .get("shares")
            .and_then(|v| v.as_array())
            .and_then(|list| {
                list.iter()
                    .find(|s| normalize_short_code(s.get("code").and_then(|v| v.as_str()).unwrap_or("")) == clean)
                    .cloned()
            })
    }

    pub fn add_share(&self, name: &str, share_path: &str, allow_delete: bool, allow_mkdir: bool, protect_local: bool) -> Value {
        let mut data = self.lock();
        let mut code = new_short_code();
        let existing: Vec<String> = as_array_mut(&mut data, "shares")
            .iter()
            .filter_map(|s| s.get("code").and_then(|v| v.as_str()).map(|x| normalize_short_code(x)))
            .collect();
        while existing.contains(&normalize_short_code(&code)) {
            code = new_short_code();
        }
        let share = json!({
            "id": new_id("sh"),
            "name": if name.trim().is_empty() { crate::paths::file_name_of(Path::new(share_path)) } else { name.trim().to_string() },
            "path": share_path,
            "token": new_token(),
            "code": code,
            "allowDelete": allow_delete,
            "allowMkdir": allow_mkdir,
            "protectLocal": protect_local,
            "createdAt": now_iso(),
            "stats": { "files": 0, "bytes": 0, "lastAt": Value::Null }
        });
        as_array_mut(&mut data, "shares").push(share.clone());
        drop(data);
        self.save();
        share
    }

    pub fn remove_share(&self, share_id: &str) -> bool {
        let mut data = self.lock();
        let list = as_array_mut(&mut data, "shares");
        let before = list.len();
        list.retain(|s| s.get("id").and_then(|v| v.as_str()) != Some(share_id));
        let removed = list.len() != before;
        drop(data);
        if removed {
            self.save();
        }
        removed
    }

    pub fn rotate_share(&self, share_id: &str) -> Option<Value> {
        let mut data = self.lock();
        let list = as_array_mut(&mut data, "shares");
        let existing: Vec<String> = list
            .iter()
            .filter_map(|s| s.get("code").and_then(|v| v.as_str()).map(|x| normalize_short_code(x)))
            .collect();
        let share = list.iter_mut().find(|s| s.get("id").and_then(|v| v.as_str()) == Some(share_id))?;
        let mut code = new_short_code();
        while existing.contains(&normalize_short_code(&code)) {
            code = new_short_code();
        }
        share["token"] = json!(new_token());
        share["code"] = json!(code);
        let out = share.clone();
        drop(data);
        self.save();
        Some(out)
    }

    pub fn update_share(&self, share_id: &str, fields: &Value) -> Option<Value> {
        let mut data = self.lock();
        let list = as_array_mut(&mut data, "shares");
        let share = list.iter_mut().find(|s| s.get("id").and_then(|v| v.as_str()) == Some(share_id))?;
        for key in ["name", "path", "allowDelete", "allowMkdir", "protectLocal"] {
            if let Some(value) = fields.get(key) {
                share[key] = value.clone();
            }
        }
        let out = share.clone();
        drop(data);
        self.save();
        Some(out)
    }

    pub fn touch_share(&self, share_id: &str, bytes: u64) {
        let mut data = self.lock();
        if let Some(list) = data.get_mut("shares").and_then(|v| v.as_array_mut()) {
            if let Some(share) = list.iter_mut().find(|s| s.get("id").and_then(|v| v.as_str()) == Some(share_id)) {
                let files = share["stats"]["files"].as_u64().unwrap_or(0) + 1;
                let total = share["stats"]["bytes"].as_u64().unwrap_or(0) + bytes;
                share["stats"]["files"] = json!(files);
                share["stats"]["bytes"] = json!(total);
                share["stats"]["lastAt"] = json!(now_iso());
            }
        }
        drop(data);
        self.save();
    }

    pub fn links(&self) -> Vec<Value> {
        self.lock().get("links").and_then(|v| v.as_array()).cloned().unwrap_or_default()
    }

    pub fn get_link(&self, link_id: &str) -> Option<Value> {
        self.links().into_iter().find(|l| l.get("id").and_then(|v| v.as_str()) == Some(link_id))
    }

    pub fn add_link(&self, fields: &Value) -> Value {
        let mut data = self.lock();
        let link = json!({
            "id": new_id("ln"),
            "name": fields.get("name").cloned().unwrap_or(json!("")),
            "host": fields.get("host").cloned().unwrap_or(json!("")),
            "port": fields.get("port").cloned().unwrap_or(json!(DEFAULT_PORT)),
            "shareId": fields.get("shareId").cloned().unwrap_or(json!("")),
            "token": fields.get("token").cloned().unwrap_or(json!("")),
            "localDir": fields.get("localDir").cloned().unwrap_or(json!("")),
            "remoteSubdir": fields.get("remoteSubdir").cloned().unwrap_or(json!("")),
            "enabled": true,
            "mirrorDelete": fields.get("mirrorDelete").cloned().unwrap_or(json!(false)),
            "excludes": fields.get("excludes").cloned().unwrap_or(json!([])),
            "createdAt": now_iso(),
            "stats": { "files": 0, "bytes": 0, "lastAt": Value::Null },
            "status": { "state": "idle", "lastError": Value::Null }
        });
        as_array_mut(&mut data, "links").push(link.clone());
        drop(data);
        self.save();
        link
    }

    pub fn update_link(&self, link_id: &str, fields: &Value) -> Option<Value> {
        let mut data = self.lock();
        let list = as_array_mut(&mut data, "links");
        let link = list.iter_mut().find(|l| l.get("id").and_then(|v| v.as_str()) == Some(link_id))?;
        if let Some(obj) = fields.as_object() {
            for (key, value) in obj {
                if ["status", "stats", "token", "id"].contains(&key.as_str()) {
                    continue;
                }
                link[key] = value.clone();
            }
        }
        let out = link.clone();
        drop(data);
        self.save();
        Some(out)
    }

    pub fn remove_link(&self, link_id: &str) -> bool {
        let mut data = self.lock();
        let list = as_array_mut(&mut data, "links");
        let before = list.len();
        list.retain(|l| l.get("id").and_then(|v| v.as_str()) != Some(link_id));
        let removed = list.len() != before;
        drop(data);
        if removed {
            self.save();
        }
        removed
    }

    pub fn set_link_status(&self, link_id: &str, status_state: &str, error: Option<&str>) {
        let mut data = self.lock();
        if let Some(link) = data
            .get_mut("links")
            .and_then(|v| v.as_array_mut())
            .and_then(|list| list.iter_mut().find(|l| l.get("id").and_then(|v| v.as_str()) == Some(link_id)))
        {
            let old_state = link["status"]["state"].as_str().unwrap_or("").to_string();
            let old_error = link["status"]["lastError"].as_str().unwrap_or("").to_string();
            let next_error = error.unwrap_or("").to_string();
            if old_state == status_state && old_error == next_error {
                return;
            }
            link["status"] = json!({ "state": status_state, "lastError": if next_error.is_empty() { Value::Null } else { json!(next_error) } });
        }
        drop(data);
        self.save();
    }

    pub fn touch_link(&self, link_id: &str, bytes: u64) {
        let mut data = self.lock();
        if let Some(link) = data
            .get_mut("links")
            .and_then(|v| v.as_array_mut())
            .and_then(|list| list.iter_mut().find(|l| l.get("id").and_then(|v| v.as_str()) == Some(link_id)))
        {
            let files = link["stats"]["files"].as_u64().unwrap_or(0) + 1;
            let total = link["stats"]["bytes"].as_u64().unwrap_or(0) + bytes;
            link["stats"]["files"] = json!(files);
            link["stats"]["bytes"] = json!(total);
            link["stats"]["lastAt"] = json!(now_iso());
        }
        drop(data);
        self.save();
    }
}

fn load_config(file: &Path) -> Value {
    let defaults = json!({
        "version": 1,
        "nodeName": hostname_string(),
        "port": DEFAULT_PORT,
        "settings": { "theme": "dark", "closeAction": "tray", "trayTipDismissed": false },
        "shares": [],
        "links": []
    });
    let raw = fs::read_to_string(file)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut out = defaults;
    if let Some(obj) = out.as_object_mut() {
        for (k, v) in raw {
            obj.insert(k, v);
        }
    }
    out
}

fn normalize_config(data: &mut Value) {
    if !data.get("settings").map(|v| v.is_object()).unwrap_or(false) {
        data["settings"] = json!({ "theme": "dark", "closeAction": "tray", "trayTipDismissed": false });
    }
    if !data["settings"].get("update").map(|v| v.is_object()).unwrap_or(false) {
        data["settings"]["update"] = json!({ "mirrors": [], "proxy": "" });
    }
    let node = data.get("nodeName").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if node.is_empty() {
        data["nodeName"] = json!(hostname_string());
    }
    if !data.get("shares").map(|v| v.is_array()).unwrap_or(false) {
        data["shares"] = json!([]);
    }
    if !data.get("links").map(|v| v.is_array()).unwrap_or(false) {
        data["links"] = json!([]);
    }

    let mut used_codes: Vec<String> = Vec::new();
    if let Some(shares) = data.get_mut("shares").and_then(|v| v.as_array_mut()) {
        for share in shares.iter_mut() {
            if !share.is_object() {
                continue;
            }
            if share.get("token").and_then(|v| v.as_str()).unwrap_or("").is_empty() {
                share["token"] = json!(new_token());
            }
            if share.get("allowDelete").map(|v| !v.is_boolean()).unwrap_or(true) {
                share["allowDelete"] = json!(false);
            }
            if share.get("allowMkdir").map(|v| !v.is_boolean()).unwrap_or(true) {
                share["allowMkdir"] = json!(true);
            }
            if share.get("protectLocal").map(|v| !v.is_boolean()).unwrap_or(true) {
                share["protectLocal"] = json!(false);
            }
            if !share.get("stats").map(|v| v.is_object()).unwrap_or(false) {
                share["stats"] = json!({ "files": 0, "bytes": 0, "lastAt": Value::Null });
            }
            let mut code = share.get("code").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let clean = normalize_short_code(&code);
            if clean.len() != 8 || used_codes.contains(&clean) {
                loop {
                    let candidate = new_short_code();
                    if !used_codes.contains(&normalize_short_code(&candidate)) {
                        code = candidate;
                        break;
                    }
                }
                share["code"] = json!(code);
            } else {
                share["code"] = json!(format_short_code(&clean));
            }
            used_codes.push(normalize_short_code(share["code"].as_str().unwrap_or("")));
        }
    }

    if let Some(links) = data.get_mut("links").and_then(|v| v.as_array_mut()) {
        for link in links.iter_mut() {
            if !link.is_object() {
                continue;
            }
            if link.get("enabled").map(|v| !v.is_boolean()).unwrap_or(true) {
                link["enabled"] = json!(true);
            }
            if link.get("mirrorDelete").map(|v| !v.is_boolean()).unwrap_or(true) {
                link["mirrorDelete"] = json!(false);
            }
            if !link.get("excludes").map(|v| v.is_array()).unwrap_or(false) {
                link["excludes"] = json!([]);
            }
            if link.get("remoteSubdir").map(|v| !v.is_string()).unwrap_or(true) {
                link["remoteSubdir"] = json!("");
            }
            if !link.get("stats").map(|v| v.is_object()).unwrap_or(false) {
                link["stats"] = json!({ "files": 0, "bytes": 0, "lastAt": Value::Null });
            }
            if !link.get("status").map(|v| v.is_object()).unwrap_or(false) {
                link["status"] = json!({ "state": "idle", "lastError": Value::Null });
            }
        }
    }
}

#[allow(dead_code)]
pub fn object_entries(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}
