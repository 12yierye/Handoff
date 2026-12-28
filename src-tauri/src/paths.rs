use std::fs;
use std::path::{Component, Path, PathBuf};

pub const PART_PREFIX: &str = ".handoff-";

/// 归一化相对路径：去掉首尾斜杠与 `.`，拒绝 `..`、冒号、保留前缀。
pub fn normalize_rel(value: &str) -> Result<String, String> {
    let text = value.replace('\\', "/");
    let mut parts: Vec<String> = Vec::new();
    for raw in text.trim().trim_matches('/').split('/') {
        if raw.is_empty() || raw == "." {
            continue;
        }
        if raw == ".." {
            return Err("路径不能包含 ..".to_string());
        }
        if raw.contains(':') {
            return Err("路径包含非法字符".to_string());
        }
        if raw.starts_with(PART_PREFIX) {
            return Err("路径包含保留前缀".to_string());
        }
        parts.push(raw.to_string());
    }
    Ok(parts.join("/"))
}

pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let root_abs = std::path::absolute(root).map_err(|e| format!("路径不可用：{}", e))?;
    let normalized = normalize_rel(rel)?;
    if normalized.is_empty() {
        return Ok(root_abs);
    }
    let mut target = root_abs.clone();
    for part in normalized.split('/') {
        target.push(part);
    }
    if !target.starts_with(&root_abs) {
        return Err("路径越界".to_string());
    }
    Ok(target)
}

pub fn is_inside(root: &Path, candidate: &Path) -> bool {
    let Ok(root_abs) = std::path::absolute(root) else { return false };
    let Ok(cand_abs) = std::path::absolute(candidate) else { return false };
    cand_abs.starts_with(&root_abs)
}

pub fn join_rel(prefix: &str, rel: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in prefix.split('/') {
        if !part.is_empty() {
            parts.push(part);
        }
    }
    for part in rel.split('/') {
        if !part.is_empty() {
            parts.push(part);
        }
    }
    parts.join("/")
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    // 支持 * 与 ?，Windows 下忽略大小写。
    let p = pattern.to_lowercase().chars().collect::<Vec<_>>();
    let t = text.to_lowercase().chars().collect::<Vec<_>>();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = ti;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn is_excluded(rel: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let normalized = rel.replace('\\', "/").trim_matches('/').to_string();
    let segments: Vec<&str> = normalized.split('/').collect();
    for raw in patterns {
        let pattern = raw.trim().trim_matches('/');
        if pattern.is_empty() {
            continue;
        }
        if pattern.contains('/') {
            if wildcard_match(pattern, &normalized) {
                return true;
            }
            if normalized == pattern || normalized.starts_with(&format!("{}/", pattern)) {
                return true;
            }
        } else if segments.iter().any(|seg| wildcard_match(pattern, seg)) {
            return true;
        }
    }
    false
}

pub fn ensure_inside_real(root: &Path, target: &Path) -> Result<(), String> {
    let root_real = fs::canonicalize(root).map_err(|e| format!("路径不可用：{}", e))?;
    let parent = target.parent().unwrap_or(target);
    let check = if target.exists() {
        fs::canonicalize(target).unwrap_or_else(|_| parent.to_path_buf())
    } else {
        fs::canonicalize(parent).map_err(|e| format!("路径不可用：{}", e))?
    };
    let root_str = root_real.to_string_lossy().to_lowercase();
    let check_str = check.to_string_lossy().to_lowercase();
    if check_str != root_str && !check_str.starts_with(&format!("{}\\", root_str.trim_end_matches('\\'))) && !check_str.starts_with(&format!("{}/", root_str.trim_end_matches('/'))) {
        return Err("路径越界".to_string());
    }
    Ok(())
}

pub fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

pub fn file_name_of(path: &Path) -> String {
    path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

#[allow(dead_code)]
pub fn components_count(path: &Path) -> usize {
    path.components().filter(|c| matches!(c, Component::Normal(_))).count()
}
