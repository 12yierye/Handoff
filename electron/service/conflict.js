'use strict';

/**
 * 接收端冲突保护 / Add-Log 数据合并。
 *
 * 策略：
 * 1. 每个共享维护一份「上次远端同步后的文件哈希」基线（存在 Handoff 数据目录，不写进站点）。
 * 2. 若本地文件自上次同步后没改过，正常覆盖（行为与旧版一致）。
 * 3. 若本地文件被改过（或首次就存在且与远端不同）：
 *    - log-data.json：与远端数据按 id 合并（同一 id 以 updatedAt 较新者为准），
 *      远端原件另存到 Handoff 数据目录的 conflicts/ 下，随后保留合并结果。
 *    - 其他文件（含 Add-Log 生成的 log.html / log.css）：保留本地文件，远端版本另存到
 *      conflicts/，绝不直接覆盖本地修改。
 * 4. protectLocal 关闭的共享保持旧的覆盖逻辑。
 */

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

function sha256File(file) {
  return new Promise((resolve, reject) => {
    const hash = crypto.createHash('sha256');
    const stream = fs.createReadStream(file);
    stream.on('error', reject);
    stream.on('data', (chunk) => hash.update(chunk));
    stream.on('end', () => resolve(hash.digest('hex')));
  });
}

function isAddLogData(rel) {
  return path.posix.basename(String(rel || '').replace(/\\/g, '/')) === 'log-data.json';
}

function timeOf(item) {
  if (!item || typeof item !== 'object') return 0;
  const raw = item.updatedAt || item.createdAt || item.deletedAt || '';
  const value = Date.parse(raw);
  return Number.isFinite(value) ? value : 0;
}

function mergeList(localList, remoteList) {
  const map = new Map();
  for (const item of Array.isArray(localList) ? localList : []) {
    if (item && typeof item === 'object' && item.id) map.set(String(item.id), item);
  }
  for (const item of Array.isArray(remoteList) ? remoteList : []) {
    if (!item || typeof item !== 'object' || !item.id) continue;
    const key = String(item.id);
    const existing = map.get(key);
    if (!existing || timeOf(item) > timeOf(existing)) map.set(key, item);
  }
  return [...map.values()];
}

function normalizeLoose(raw) {
  if (!raw || typeof raw !== 'object') throw new Error('不是合法日志数据');
  const entries = Array.isArray(raw.entries) ? raw.entries : [];
  const violations = Array.isArray(raw.violations) ? raw.violations : [];
  const members = Array.isArray(raw.members) ? raw.members : [];
  if (!Array.isArray(raw.entries) && !Array.isArray(raw.violations)) {
    throw new Error('缺少 entries / violations');
  }
  return { schema: 3, updatedAt: String(raw.updatedAt || ''), members, entries, violations };
}

/** 按 id 合并两份 Add-Log 数据，冲突条目以 updatedAt 更新的一方为准 */
function mergeAddLogStores(localRaw, remoteRaw) {
  const local = normalizeLoose(localRaw);
  const remote = normalizeLoose(remoteRaw);
  const merged = {
    schema: 3,
    updatedAt:
      Date.parse(remote.updatedAt) > Date.parse(local.updatedAt)
        ? remote.updatedAt
        : local.updatedAt || new Date().toISOString(),
    members: mergeList(local.members, remote.members),
    entries: mergeList(local.entries, remote.entries),
    violations: mergeList(local.violations, remote.violations)
  };
  return merged;
}

function safeStamp() {
  const d = new Date();
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}-${Math.random()
    .toString(36)
    .slice(2, 6)}`;
}

class ConflictStore {
  constructor(dataDir) {
    this.dataDir = dataDir;
    this.baselines = new Map();
  }

  _baselineFile(shareId) {
    return path.join(this.dataDir, 'baselines', `${shareId}.json`);
  }

  _loadBaselines(shareId) {
    if (this.baselines.has(shareId)) return this.baselines.get(shareId);
    let files = {};
    try {
      const raw = JSON.parse(fs.readFileSync(this._baselineFile(shareId), 'utf8'));
      if (raw && raw.files && typeof raw.files === 'object') files = raw.files;
    } catch {
      files = {};
    }
    this.baselines.set(shareId, files);
    return files;
  }

  _saveBaselines(shareId) {
    const files = this.baselines.get(shareId) || {};
    const file = this._baselineFile(shareId);
    try {
      fs.mkdirSync(path.dirname(file), { recursive: true });
      const tmp = `${file}.${process.pid}.tmp`;
      fs.writeFileSync(tmp, JSON.stringify({ files }, null, 2), 'utf8');
      fs.renameSync(tmp, file);
    } catch {
      /* 基线写入失败不阻塞传输，本轮退回为无基线（下次仍会保护本地文件） */
    }
  }

  getBaseline(shareId, rel) {
    const files = this._loadBaselines(shareId);
    return files[rel] || '';
  }

  setBaseline(shareId, rel, hash) {
    const files = this._loadBaselines(shareId);
    if (files[rel] === hash) return;
    files[rel] = hash;
    this._saveBaselines(shareId);
  }

  removeBaseline(shareId, rel) {
    const files = this._loadBaselines(shareId);
    if (!Object.prototype.hasOwnProperty.call(files, rel)) return;
    delete files[rel];
    this._saveBaselines(shareId);
  }

  /** 把远端冲突版本原样保存到 Handoff 数据目录，返回路径 */
  stashConflict(shareId, rel, sourceFile) {
    const cleanRel = String(rel || '')
      .replace(/\\/g, '/')
      .split('/')
      .filter((part) => part && part !== '.' && part !== '..')
      .join(path.sep);
    const dir = path.join(this.dataDir, 'conflicts', shareId, safeStamp());
    const target = path.join(dir, cleanRel || 'file');
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.copyFileSync(sourceFile, target);
    return target;
  }

  acceptFile(shareId, rel, dest) {
    return sha256File(dest).then((hash) => {
      this.setBaseline(shareId, rel, hash);
      return hash;
    });
  }
}

module.exports = { ConflictStore, sha256File, isAddLogData, mergeAddLogStores, mergeList };
