'use strict';

const bridge = window.handoff;
const $ = (selector) => document.querySelector(selector);
const $$ = (selector) => Array.from(document.querySelectorAll(selector));

const app = {
  data: null,
  info: null,
  logs: [],
  lastSeq: 0,
  filter: 'all',
  view: 'receive',
  modal: null,
  modalCleanup: null,
  settingsDraft: null,
  themeMode: 'dark',
  menu: null,
  online: null,
  unread: false,
  logsPrimed: false,
  logsSignature: '',
  shareSig: '',
  linkSig: '',
  sharePending: false,
  linkPending: false,
};

const VIEWS = {
  receive: {
    title: '我共享的文件夹',
    desc: '对方用共享码写入这些文件夹。',
    primary: '选择文件夹',
    icon: '#i-inbox',
  },
  send: {
    title: '发送的文件夹',
    desc: '本地改动自动发送给对方。',
    primary: '添加同步',
    icon: '#i-send',
  },
  logs: {
    title: '传输记录',
    desc: '接收与发送记录。',
    primary: null,
    icon: '#i-terminal',
  },
};

const STATUS = {
  watching: { text: '同步中', pill: 'live' },
  connecting: { text: '连接中', pill: 'warn' },
  error: { text: '需要处理', pill: 'bad' },
  idle: { text: '已暂停', pill: 'idle' },
};

/* ------------------------------------------------------------------ helpers */

function icon(name, extra = '') {
  return `<svg class="icon ${extra}" aria-hidden="true"><use href="${name}"></use></svg>`;
}

function esc(value) {
  return String(value ?? '').replace(/[&<>"']/g, (char) => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
  }[char]));
}

function fmtSize(value) {
  let size = Number(value || 0);
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let index = 0;
  while (size >= 1024 && index < units.length - 1) {
    size /= 1024;
    index += 1;
  }
  return index === 0 ? `${Math.round(size)} B` : `${size.toFixed(1)} ${units[index]}`;
}

function relTime(iso) {
  if (!iso) return '—';
  const time = new Date(iso).getTime();
  if (!Number.isFinite(time)) return '—';
  const diff = Date.now() - time;
  if (diff < 45e3) return '刚刚';
  if (diff < 3600e3) return `${Math.floor(diff / 60e3)} 分钟前`;
  if (diff < 86400e3) return `${Math.floor(diff / 3600e3)} 小时前`;
  if (diff < 7 * 86400e3) return `${Math.floor(diff / 86400e3)} 天前`;
  const date = new Date(time);
  const pad = (num) => String(num).padStart(2, '0');
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

function fmtClock(iso) {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '--:--:--';
  return date.toLocaleTimeString('zh-CN', { hour12: false });
}

function fmtHostPort(host, port) {
  const value = String(host || '');
  return value.includes(':') ? `[${value}]:${port}` : `${value}:${port}`;
}

const systemLight = window.matchMedia('(prefers-color-scheme: light)');

function resolveTheme(mode) {
  if (mode === 'light') return 'light';
  if (mode === 'dark') return 'dark';
  return systemLight.matches ? 'light' : 'dark';
}

function applyTheme(mode) {
  app.themeMode = mode || 'dark';
  const resolved = resolveTheme(app.themeMode);
  document.documentElement.dataset.theme = resolved;
  document.documentElement.style.colorScheme = resolved;
}

systemLight.addEventListener('change', () => {
  if (app.themeMode === 'system') applyTheme('system');
});

function cleanError(error) {
  let text = error && error.message ? String(error.message) : String(error);
  const marker = text.lastIndexOf('Error: ');
  if (text.includes('Error invoking remote method') && marker >= 0) {
    text = text.slice(marker + 7);
  }
  return text.trim() || '操作失败';
}

async function call(method, ...args) {
  try {
    return await bridge[method](...args);
  } catch (error) {
    throw new Error(cleanError(error));
  }
}

function toast(message, type = 'info') {
  const node = document.createElement('div');
  node.className = `toast ${type === 'error' ? 'error' : ''}`;
  node.innerHTML = `${icon(type === 'error' ? '#i-alert' : '#i-check')}<span>${esc(message)}</span>`;
  $('#toasts').appendChild(node);
  setTimeout(() => {
    node.style.transition = 'opacity .2s ease';
    node.style.opacity = '0';
    setTimeout(() => node.remove(), 220);
  }, 3000);
}

/* ------------------------------------------------------------------ routing */

function currentView() {
  const hash = location.hash.replace('#', '');
  return VIEWS[hash] ? hash : 'receive';
}

function navigate(view) {
  if (view === 'logs') app.unread = false;
  if (location.hash === `#${view}`) {
    app.view = view;
    renderAll();
    return;
  }
  location.hash = view;
}

window.addEventListener('hashchange', () => {
  app.view = currentView();
  if (app.view === 'logs') app.unread = false;
  $('#main').scrollTop = 0;
  renderAll();
});

function renderAll(force = false) {
  const view = app.view;
  $$('.nav-item').forEach((button) => button.classList.toggle('active', button.dataset.view === view));
  $$('.view').forEach((section) => section.classList.toggle('hidden', section.id !== `view-${view}`));

  const meta = VIEWS[view];
  $('#pageTitle').textContent = meta.title;
  $('#pageDesc').textContent = meta.desc;
  $('#btnPrimary').classList.toggle('hidden', !meta.primary);
  if (meta.primary) $('#btnPrimaryText').textContent = meta.primary;

  const data = app.data;
  $('#countReceive').textContent = data ? data.shares.length : 0;
  $('#countSend').textContent = data ? data.links.length : 0;

  renderHeader();
  renderShares(force);
  renderLinks(force);
  renderLogs();
  renderUnread();
}

function renderHeader() {
  if (app.info) {
    const versionEl = $('#settingsVersion');
    if (versionEl) versionEl.textContent = `v${app.info.version}`;
    document.title = `Handoff v${app.info.version}`;
  }
  const data = app.data;
  if (!data) return;
  $('#nodeName').textContent = data.node || 'Handoff';
  const addresses = data.addresses || [];
  const primary = data.displayAddress || addresses[0] || null;
  const nodeAddr = $('#nodeAddr');
  nodeAddr.textContent = primary ? fmtHostPort(primary, data.port) : `端口 ${data.port}`;
  nodeAddr.title = addresses.length
    ? addresses.map((item) => fmtHostPort(item, data.port)).join('\n')
    : '没有检测到可用的网卡地址';
}

function setOnline(online) {
  if (app.online === online) return;
  app.online = online;
  const dot = $('#dot');
  dot.classList.toggle('online', online);
  dot.classList.toggle('offline', !online);
}

function renderUnread() {
  $('#logDot').classList.toggle('hidden', !app.unread);
}

/* ------------------------------------------------------------------- lists */

function renderShares(force = false) {
  const shares = (app.data && app.data.shares) || [];
  const files = shares.reduce((sum, share) => sum + Number(share.stats?.files || 0), 0);
  const bytes = shares.reduce((sum, share) => sum + Number(share.stats?.bytes || 0), 0);
  $('#receiveSummary').textContent = shares.length
    ? `${shares.length} 个共享 · 已接收 ${files} 个文件 · ${fmtSize(bytes)}`
    : '';
  $('#shareEmpty').classList.toggle('hidden', shares.length > 0);

  const signature = JSON.stringify(shares);
  if (!force && signature === app.shareSig) return;
  if (!force && document.querySelector('#shareList .card:hover, #shareList .card:focus-within')) {
    app.sharePending = true;
    return;
  }
  app.shareSig = signature;
  app.sharePending = false;

  $('#shareList').innerHTML = shares.map((share) => {
    const stats = share.stats || {};
    const active = Boolean(stats.lastAt);
    const id = esc(share.id);
    const pairDisabled = share.pair ? '' : 'disabled';
    return `
      <article class="card receive">
        <div class="card-top">
          <div class="card-icon">${icon('#i-folder')}</div>
          <div class="card-title">
            <h3>${esc(share.name)}</h3>
            <p class="path" title="${esc(share.path)}">${esc(share.path)}</p>
          </div>
          <span class="pill ${active ? 'ok' : 'idle'}"><span class="pill-dot"></span>${active ? '已接收' : '等待对方'}</span>
        </div>
        <div class="share-code-row">
          <span class="share-code" title="共享码">${esc(share.pair || '—')}</span>
          <span class="share-code-note">共享码</span>
          ${share.allowDelete ? '<span class="tag warn">可删除</span>' : ''}
        </div>
        <div class="stats">
          <div class="stat"><strong>${Number(stats.files || 0)}</strong><span>已接收文件</span></div>
          <div class="stat"><strong>${fmtSize(stats.bytes)}</strong><span>总大小</span></div>
          <div class="stat"><strong>${relTime(stats.lastAt)}</strong><span>最近活动</span></div>
        </div>
        <div class="card-actions">
          <button class="btn primary sm" data-action="copyPair" data-id="${id}" ${pairDisabled} title="${share.pair ? '复制共享码' : '没有可用地址'}">${icon('#i-copy')}复制共享码</button>
          <button class="btn ghost sm" data-action="openShare" data-id="${id}">${icon('#i-folder')}打开文件夹</button>
          <button class="icon-btn menu-btn" data-action="menuShare" data-id="${id}" title="更多操作">${icon('#i-more')}</button>
        </div>
      </article>`;
  }).join('');
}

function renderLinks(force = false) {
  const links = (app.data && app.data.links) || [];
  const files = links.reduce((sum, link) => sum + Number(link.stats?.files || 0), 0);
  const bytes = links.reduce((sum, link) => sum + Number(link.stats?.bytes || 0), 0);
  $('#sendSummary').textContent = links.length
    ? `${links.length} 个同步 · 已发送 ${files} 个文件 · ${fmtSize(bytes)}`
    : '';
  $('#linkEmpty').classList.toggle('hidden', links.length > 0);

  const signature = JSON.stringify(links);
  if (!force && signature === app.linkSig) return;
  if (!force && document.querySelector('#linkList .card:hover, #linkList .card:focus-within')) {
    app.linkPending = true;
    return;
  }
  app.linkSig = signature;
  app.linkPending = false;

  $('#linkList').innerHTML = links.map((link) => {
    const stats = link.stats || {};
    const status = link.status || { state: 'idle' };
    const meta = STATUS[status.state] || STATUS.idle;
    const remote = link.remoteSubdir
      ? `${fmtHostPort(link.host, link.port)}/${link.remoteSubdir}`
      : fmtHostPort(link.host, link.port);
    const id = esc(link.id);
    const error = status.lastError && status.state === 'error' ? status.lastError : '';
    return `
      <article class="card send">
        <div class="card-top">
          <div class="card-icon">${icon('#i-send')}</div>
          <div class="card-title">
            <h3>${esc(link.name)}</h3>
            <p class="path" title="${esc(link.localDir)}">${esc(link.localDir)}</p>
          </div>
          <span class="pill ${meta.pill}"><span class="pill-dot"></span>${meta.text}</span>
        </div>
        <div class="route">
          <div class="end"><span>本地</span><code title="${esc(link.localDir)}">${esc(link.localDir)}</code></div>
          <div class="arrow">${icon('#i-arrow')}</div>
          <div class="end"><span>远端</span><code title="${esc(remote)}">${esc(remote)}</code></div>
        </div>
        ${error ? `<div class="error-banner">${icon('#i-alert')}<span>${esc(error)}</span></div>` : ''}
        <div class="stats">
          <div class="stat"><strong>${Number(stats.files || 0)}</strong><span>已发送文件</span></div>
          <div class="stat"><strong>${fmtSize(stats.bytes)}</strong><span>总大小</span></div>
          <div class="stat"><strong>${relTime(stats.lastAt)}</strong><span>最近活动</span></div>
        </div>
        <div class="card-actions">
          <button class="btn primary sm" data-action="syncLink" data-id="${id}" ${link.enabled ? '' : 'disabled'}>${icon('#i-refresh')}立即同步</button>
          <button class="btn ghost sm" data-action="mkdirRemote" data-id="${id}">${icon('#i-folder-plus')}新建远端文件夹</button>
          <button class="btn ghost sm" data-action="toggleLink" data-id="${id}">${icon(link.enabled ? '#i-pause' : '#i-play')}${link.enabled ? '暂停' : '继续'}</button>
          <button class="icon-btn menu-btn" data-action="menuLink" data-id="${id}" title="更多操作">${icon('#i-more')}</button>
        </div>
      </article>`;
  }).join('');
}

/* -------------------------------------------------------------------- logs */

function renderLogs() {
  const entries = app.logs.filter((entry) => {
    if (app.filter === 'all') return true;
    if (app.filter === 'error') return entry.level === 'error' || entry.level === 'warn';
    const direction = entry.link ? 'send' : entry.share ? 'receive' : 'system';
    return direction === app.filter;
  });

  const container = $('#logs');
  const signature = `${app.view}|${app.filter}|${entries.length}|${entries[0]?.seq || 0}`;
  if (signature === app.logsSignature) return;
  app.logsSignature = signature;
  const previousTop = container.scrollTop;
  const ordered = entries.slice().reverse();

  container.innerHTML = ordered.map((entry) => {
    const direction = entry.link ? 'send' : entry.share ? 'receive' : 'system';
    const levelClass = entry.level === 'error' ? 'error' : entry.level === 'warn' ? 'warn' : direction;
    const iconName = entry.level === 'error' ? '#i-alert'
      : entry.level === 'warn' ? '#i-alert'
        : direction === 'send' ? '#i-send'
          : direction === 'receive' ? '#i-inbox'
            : '#i-info';
    return `
      <div class="log-row ${levelClass}">
        <span class="log-time">${fmtClock(entry.ts)}</span>
        <span class="log-dir">${icon(iconName)}</span>
        <span class="log-msg">${esc(entry.msg)}</span>
      </div>`;
  }).join('');

  const empty = entries.length === 0 && app.view === 'logs';
  if (empty) {
    const title = $('#logsEmpty').querySelector('h3');
    if (title) title.textContent = app.logs.length ? '没有符合条件的记录' : '还没有记录';
  }
  $('#logsEmpty').classList.toggle('hidden', !empty);
  $('#logs').style.display = empty ? 'none' : '';
  container.scrollTop = previousTop < 40 ? 0 : previousTop;
}

/* ------------------------------------------------------------ context menu */

function closeContextMenu() {
  if (app.menu) {
    app.menu.remove();
    app.menu = null;
  }
}

function openContextMenu(anchor, id, items) {
  closeContextMenu();
  const menu = document.createElement('div');
  menu.className = 'context-menu';
  menu.innerHTML = items.map((item) => `
    <button data-menu-action="${item.action}" class="${item.danger ? 'danger' : ''}">
      ${icon(item.icon)}<span>${esc(item.label)}</span>
    </button>`).join('');
  document.body.appendChild(menu);

  const rect = anchor.getBoundingClientRect();
  const size = menu.getBoundingClientRect();
  const left = Math.max(8, Math.min(rect.right - size.width, window.innerWidth - size.width - 8));
  let top = rect.bottom + 6;
  if (top + size.height > window.innerHeight - 8) top = rect.top - size.height - 6;
  menu.style.left = `${left}px`;
  menu.style.top = `${Math.max(8, top)}px`;

  menu.addEventListener('click', (event) => {
    const button = event.target.closest('[data-menu-action]');
    if (!button) return;
    event.stopPropagation();
    const action = button.dataset.menuAction;
    closeContextMenu();
    handleAction(action, id, anchor);
  });

  app.menu = menu;
}

/* ------------------------------------------------------------------- modal */

function openModal({ title, subtitle = '', iconName = '#i-folder', tone = '', body, okText = '确定', danger = false, hideCancel = false, onOk }) {
  app.modal = { onOk, resolve: null };
  app.modalCleanup = null;
  $('#modalTitle').textContent = title;
  $('#modalSubtitle').textContent = subtitle;
  const iconBox = $('#modalIcon');
  iconBox.className = `modal-icon ${tone}`;
  iconBox.innerHTML = icon(iconName);
  $('#modalBody').innerHTML = `<div class="form-error hidden" id="formError"></div>${body}`;
  $('#modalBody').scrollTop = 0;
  const ok = $('#modalOk');
  ok.textContent = okText;
  ok.className = `btn ${danger ? 'danger' : 'primary'}`;
  ok.disabled = false;
  $('#modalCancel').classList.toggle('hidden', hideCancel);
  $('#modalBackdrop').classList.remove('hidden');
  const first = $('#modalBody input[type="text"], #modalBody textarea');
  if (first) setTimeout(() => first.focus(), 60);
}

function closeModal(result = false) {
  $('#modalBackdrop').classList.add('hidden');
  const modal = app.modal;
  app.modal = null;
  if (!result && app.modalCleanup) {
    const cleanup = app.modalCleanup;
    app.modalCleanup = null;
    try {
      cleanup();
    } catch {
      /* ignore */
    }
  }
  if (modal && modal.resolve) modal.resolve(result);
}

function showFormError(message) {
  const box = $('#formError');
  if (!box) {
    toast(message, 'error');
    return;
  }
  box.textContent = message;
  box.classList.remove('hidden');
  box.scrollIntoView({ block: 'nearest' });
}

function setFieldError(target, message) {
  const input = typeof target === 'string' ? document.getElementById(target) : target;
  if (!input) {
    showFormError(message);
    return;
  }
  const field = input.closest('.field') || input.parentElement;
  let box = field ? field.querySelector('.field-error') : null;
  if (!box && field) {
    box = document.createElement('p');
    box.className = 'field-error';
    field.appendChild(box);
  }
  if (box) box.textContent = message;
  input.classList.add('is-invalid');
  input.focus();
}

function confirmModal({ title, subtitle = '', message, okText = '确定', iconName = '#i-alert' }) {
  return new Promise((resolve) => {
    openModal({
      title,
      subtitle,
      iconName,
      tone: 'danger',
      body: `<p class="modal-text">${esc(message)}</p>`,
      okText,
      danger: true,
      onOk: async () => {
        resolve(true);
        return true;
      },
    });
    if (app.modal) app.modal.resolve = resolve;
  });
}

/* ------------------------------------------------------------------- forms */

async function browse(inputId) {
  const input = document.getElementById(inputId);
  const current = input && input.value.trim();
  const folder = await call('pickFolder', current ? { defaultPath: current } : {});
  if (!folder) return;
  if (input) input.value = folder;
}

function excludeRow(value = '') {
  return `<div class="exclude-row"><input type="text" value="${esc(value)}" placeholder="例如 build" /><button type="button" class="icon-btn" data-remove-exclude title="移除">${icon('#i-x')}</button></div>`;
}

function excludesEditor(values = []) {
  return `
    <div class="field">
      <span>排除规则</span>
      <div class="exclude-list" id="excludeList">${values.map(excludeRow).join('')}</div>
      <button type="button" class="btn ghost sm" data-add-exclude>+ 添加规则</button>
    </div>`;
}

function addExcludeRow(value = '') {
  const list = $('#excludeList');
  if (!list) return;
  list.insertAdjacentHTML('beforeend', excludeRow(value));
  list.lastElementChild?.querySelector('input')?.focus();
}

function collectExcludes() {
  return $$('#excludeList input').map((input) => input.value.trim()).filter(Boolean);
}

function syncSettingsControls() {
  const draft = app.settingsDraft;
  if (!draft) return;
  $$('#s_theme [data-theme-opt]').forEach((btn) => btn.classList.toggle('active', btn.dataset.themeOpt === draft.theme));
  $$('#s_close [data-close-opt]').forEach((btn) => btn.classList.toggle('active', btn.dataset.closeOpt === draft.closeAction));
}

function openSettings() {
  const data = app.data || {};
  const settings = data.settings || {
    theme: app.themeMode,
    closeAction: 'tray',
    trayTipDismissed: false,
    nodeName: data.node || '',
  };
  const savedTheme = settings.theme || 'dark';
  app.settingsDraft = { theme: savedTheme, closeAction: settings.closeAction || 'tray' };
  const active = (flag) => (flag ? 'active' : '');
  openModal({
    title: '设置',
    iconName: '#i-settings',
    okText: '保存',
    body: `
      <div class="field">
        <span>主题</span>
        <div class="seg" id="s_theme">
          <button type="button" data-theme-opt="dark" class="${active(app.settingsDraft.theme === 'dark')}">深色</button>
          <button type="button" data-theme-opt="light" class="${active(app.settingsDraft.theme === 'light')}">浅色</button>
          <button type="button" data-theme-opt="system" class="${active(app.settingsDraft.theme === 'system')}">跟随系统</button>
        </div>
      </div>
      <div class="field">
        <span>关闭窗口时</span>
        <div class="seg" id="s_close">
          <button type="button" data-close-opt="tray" class="${active(app.settingsDraft.closeAction === 'tray')}">最小化到托盘</button>
          <button type="button" data-close-opt="quit" class="${active(app.settingsDraft.closeAction === 'quit')}">直接退出</button>
        </div>
      </div>
      <label class="field">
        <span>设备名称 <span class="optional">选填</span></span>
        <input id="s_node" type="text" maxlength="32" value="${esc(settings.nodeName || '')}" placeholder="默认使用电脑名称" />
      </label>
      <div class="field">
        <div class="update-head">
          <span>检查更新 <span class="optional">当前 v${esc((app.info && app.info.version) || (data.version || ''))}</span></span>
          <button type="button" class="btn ghost sm" id="s_checkUpdate">检查更新</button>
        </div>
        <div class="update-status" id="s_updateStatus">使用 GitHub 与内置镜像检查</div>
      </div>
      <details class="advanced">
        <summary>${icon('#i-chevron')}镜像与代理</summary>
        <div class="advanced-body">
          <label class="field"><span>代理 <span class="optional">留空</span></span><input id="s_proxy" type="text" value="${esc((settings.update && settings.update.proxy) || '')}" placeholder="http://127.0.0.1:7890" /></label>
          <label class="field"><span>自定义镜像 <span class="optional">每行一个</span></span><textarea id="s_mirrors" rows="3" placeholder="https://example.com/">${esc(((settings.update && settings.update.mirrors) || []).join('\n'))}</textarea></label>
        </div>
      </details>`,
    onOk: async () => {
      const draft = app.settingsDraft || {};
      const saved = await call('updateSettings', {
        theme: draft.theme,
        closeAction: draft.closeAction,
        nodeName: $('#s_node').value.trim(),
        trayTipDismissed: app.data && app.data.settings ? app.data.settings.trayTipDismissed === true : true,
        update: {
          proxy: ($('#s_proxy') && $('#s_proxy').value.trim()) || '',
          mirrors: ($('#s_mirrors') && $('#s_mirrors').value.split(/\r?\n/).map((line) => line.trim()).filter(Boolean)) || [],
        },
      });
      app.settingsDraft = null;
      app.modalCleanup = null;
      applyTheme(saved.theme);
      await refreshState(true);
      toast('已保存');
      return true;
    },
  });
  app.modalCleanup = () => {
    app.settingsDraft = null;
    applyTheme(savedTheme);
  };
  syncSettingsControls();
  bindUpdateControls();
}

function bindUpdateControls() {
  const button = $('#s_checkUpdate');
  const status = $('#s_updateStatus');
  if (!button || !status) return;
  let info = null;
  const setStatus = (html) => { status.innerHTML = html; };
  const runDownload = async (asset, sha) => {
    if (!asset) {
      setStatus('该版本没有可下载的 Windows 安装包');
      return;
    }
    setStatus(`正在下载 ${esc(asset.name)}…`);
    try {
      const result = await call('downloadUpdate', asset.name, asset.url, sha ? sha.url : '');
      setStatus(`下载完成并通过 SHA-256 校验，已打开所在文件夹：<span class="mono">${esc(result.path)}</span>`);
    } catch (error) {
      setStatus(`下载失败：${esc(cleanError(error))}`);
    }
  };
  button.addEventListener('click', async () => {
    button.disabled = true;
    setStatus('正在检查更新…');
    try {
      info = await call('checkUpdate');
      if (!info.hasUpdate) {
        setStatus(`已是最新版本 v${esc(info.current)}`);
        return;
      }
      setStatus(`<strong>发现新版本 v${esc(info.latest)}</strong> <button type="button" class="btn primary sm" id="s_downloadUpdate">下载更新</button><div class="update-notes">${esc((info.notes || '').slice(0, 240))}</div>`);
      const downloadBtn = $('#s_downloadUpdate');
      if (downloadBtn) downloadBtn.addEventListener('click', () => runDownload(info.asset, info.shaAsset));
    } catch (error) {
      setStatus(`检查失败：${esc(cleanError(error))}`);
    } finally {
      button.disabled = false;
    }
  });
}

function openShareForm(share = null) {
  const editing = Boolean(share);
  openModal({
    title: editing ? '编辑共享' : '选择文件夹',
    iconName: '#i-inbox',
    okText: editing ? '保存' : '生成共享码',
    body: `
      <label class="field">
        <span>文件夹 <span class="req">必填</span></span>
        <div class="input-row">
          <input id="f_path" type="text" value="${esc(share?.path || '')}" placeholder="选择要共享的文件夹" />
          <button type="button" class="btn ghost" data-browse="f_path">${icon('#i-folder')}选择</button>
        </div>
      </label>
      <details class="advanced" ${editing ? 'open' : ''}>
        <summary>${icon('#i-chevron')}更多</summary>
        <div class="advanced-body">
          <label class="field"><span>名称 <span class="optional">选填</span></span><input id="f_name" type="text" value="${esc(share?.name || '')}" placeholder="默认使用文件夹名" /></label>
        </div>
      </details>
      <label class="option-row">
        <span class="option-text"><strong>允许删除文件</strong></span>
        <span class="switch"><input type="checkbox" id="f_del" ${share?.allowDelete ? 'checked' : ''} /><span class="track"></span></span>
      </label>`,
    onOk: async () => {
      const path = $('#f_path').value.trim();
      if (!path) {
        setFieldError('f_path', '请选择文件夹');
        return false;
      }
      const payload = {
        name: $('#f_name').value.trim(),
        path,
        allowDelete: $('#f_del').checked,
      };
      if (editing) {
        await call('updateShare', share.id, payload);
        await refreshState(true);
        toast('已保存');
        return true;
      }
      const created = await call('createShare', payload);
      await refreshState(true);
      if (created && created.pair) {
        try {
          await call('copyText', created.pair);
          toast('共享码已复制');
        } catch {
          toast('已创建');
        }
      } else {
        toast('已创建');
      }
      return true;
    },
  });
}

function openLinkForm() {
  openModal({
    title: '添加同步',
    iconName: '#i-send',
    tone: 'send',
    okText: '开始同步',
    body: `
      <label class="field">
        <span>设备地址 <span class="req">必填</span></span>
        <input id="f_host" type="text" placeholder="192.168.1.10 或 IP:端口" />
      </label>
      <label class="field">
        <span>共享码 <span class="req">必填</span></span>
        <input id="f_pair" type="text" maxlength="9" placeholder="XXXX-XXXX" autocomplete="off" />
      </label>
      <label class="field">
        <span>本地文件夹 <span class="req">必填</span></span>
        <div class="input-row">
          <input id="f_local" type="text" placeholder="选择要发送的文件夹" />
          <button type="button" class="btn ghost" data-browse="f_local">${icon('#i-folder')}选择</button>
        </div>
      </label>
      <details class="advanced">
        <summary>${icon('#i-chevron')}更多</summary>
        <div class="advanced-body">
          <label class="field"><span>名称 <span class="optional">选填</span></span><input id="f_name" type="text" placeholder="默认使用文件夹名" /></label>
          <label class="field"><span>子目录 <span class="optional">选填</span></span><input id="f_sub" type="text" placeholder="同步到对方子目录" /></label>
          <label class="option-row">
            <span class="option-text"><strong>同步删除</strong></span>
            <span class="switch"><input type="checkbox" id="f_mirror" /><span class="track"></span></span>
          </label>
          ${excludesEditor()}
        </div>
      </details>`,
    onOk: async () => {
      const host = $('#f_host').value.trim();
      const pair = $('#f_pair').value.trim();
      const localDir = $('#f_local').value.trim();
      if (!host) {
        setFieldError('f_host', '请填写设备地址');
        return false;
      }
      if (!/^[A-Za-z0-9]{4}-?[A-Za-z0-9]{4}$/.test(pair)) {
        setFieldError('f_pair', '请输入 8 位共享码');
        return false;
      }
      if (!localDir) {
        setFieldError('f_local', '请选择本地文件夹');
        return false;
      }
      const payload = {
        host,
        name: $('#f_name').value.trim(),
        localDir,
        remoteSubdir: $('#f_sub').value.trim(),
        mirrorDelete: $('#f_mirror').checked,
        excludes: collectExcludes(),
        pair,
      };
      await call('createLink', payload);
      await refreshState(true);
      toast('已开始同步');
      return true;
    },
  });
}

function openLinkEditForm(link) {
  openModal({
    title: '编辑同步',
    iconName: '#i-send',
    tone: 'send',
    okText: '保存',
    body: `
      <label class="field">
        <span>本地文件夹 <span class="req">必填</span></span>
        <div class="input-row">
          <input id="f_local" type="text" value="${esc(link.localDir)}" placeholder="选择要发送的文件夹" />
          <button type="button" class="btn ghost" data-browse="f_local">${icon('#i-folder')}选择</button>
        </div>
      </label>
      <details class="advanced">
        <summary>${icon('#i-chevron')}更多</summary>
        <div class="advanced-body">
          <label class="field"><span>名称 <span class="optional">选填</span></span><input id="f_name" type="text" value="${esc(link.name)}" placeholder="默认使用文件夹名" /></label>
          <label class="field"><span>子目录 <span class="optional">选填</span></span><input id="f_sub" type="text" value="${esc(link.remoteSubdir || '')}" placeholder="同步到对方子目录" /></label>
          <label class="option-row">
            <span class="option-text"><strong>同步删除</strong></span>
            <span class="switch"><input type="checkbox" id="f_mirror" ${link.mirrorDelete ? 'checked' : ''} /><span class="track"></span></span>
          </label>
          ${excludesEditor(link.excludes || [])}
        </div>
      </details>`,
    onOk: async () => {
      const localDir = $('#f_local').value.trim();
      if (!localDir) {
        setFieldError('f_local', '请选择本地文件夹');
        return false;
      }
      await call('updateLink', link.id, {
        name: $('#f_name').value.trim(),
        localDir,
        remoteSubdir: $('#f_sub').value.trim(),
        mirrorDelete: $('#f_mirror').checked,
        excludes: collectExcludes(),
      });
      await refreshState(true);
      toast('已保存');
      return true;
    },
  });
}

function openMkdirForm(link) {
  openModal({
    title: '新建远端文件夹',
    iconName: '#i-folder-plus',
    okText: '创建',
    body: `
      <label class="field">
        <span>文件夹名 <span class="req">必填</span></span>
        <input id="f_dir" type="text" placeholder="例如 feature/ui" />
      </label>`,
    onOk: async () => {
      const value = $('#f_dir').value.trim();
      if (!value) {
        setFieldError('f_dir', '请填写文件夹名');
        return false;
      }
      await call('mkdirRemote', link.id, value);
      toast('已创建');
      return true;
    },
  });
}

/* ----------------------------------------------------------------- actions */

async function handleAction(action, id, anchor) {
  const share = ((app.data && app.data.shares) || []).find((item) => item.id === id);
  const link = ((app.data && app.data.links) || []).find((item) => item.id === id);

  try {
    if (action === 'newShare') {
      openShareForm();
      return;
    }
    if (action === 'newLink') {
      openLinkForm();
      return;
    }
    if (action === 'editShare' && share) {
      openShareForm(share);
      return;
    }
    if (action === 'editLink' && link) {
      openLinkEditForm(link);
      return;
    }
    if (action === 'copyPair') {
      if (!share || !share.pair) {
        toast('没有可用地址', 'error');
        return;
      }
      await call('copyText', share.pair);
      toast('共享码已复制');
      return;
    }
    if (action === 'openShare') {
      await call('openShare', id);
      return;
    }
    if (action === 'rotateShare') {
      const ok = await confirmModal({
        title: '重置共享码？',
        subtitle: '旧共享码会立即失效。',
        message: '对方需要重新获取共享码。',
        okText: '重置共享码',
      });
      if (!ok) return;
      const updated = await call('rotateShare', id);
      await refreshState(true);
      if (updated && updated.pair) {
        try {
          await call('copyText', updated.pair);
          toast('新共享码已生成并复制');
        } catch {
          toast('共享码已重新生成');
        }
      } else {
        toast('共享码已重新生成');
      }
      return;
    }
    if (action === 'deleteShare') {
      const ok = await confirmModal({
        title: '停止共享？',
        subtitle: '不会删除磁盘文件。',
        message: '对方将无法再写入此文件夹。',
        okText: '停止共享',
      });
      if (!ok) return;
      await call('deleteShare', id);
      await refreshState(true);
      toast('已停止共享');
      return;
    }
    if (action === 'toggleLink' && link) {
      await call('toggleLink', id, !link.enabled);
      await refreshState(true);
      toast(link.enabled ? '已暂停' : '已继续');
      return;
    }
    if (action === 'syncLink') {
      await call('syncLink', id);
      await refreshState(true);
      toast('已重新同步');
      return;
    }
    if (action === 'testLink') {
      const info = await call('testLink', id);
      const name = (info && info.share && info.share.name) || (info && info.node) || '对方';
      toast(`连接正常：${name}`);
      return;
    }
    if (action === 'mkdirRemote' && link) {
      openMkdirForm(link);
      return;
    }
    if (action === 'deleteLink') {
      const ok = await confirmModal({
        title: '删除同步？',
        subtitle: '不会删除任何一端的文件。',
        message: '删除后会停止同步这个本地文件夹。',
        okText: '删除',
      });
      if (!ok) return;
      await call('deleteLink', id);
      await refreshState(true);
      toast('已删除');
      return;
    }
    if (action === 'menuShare' && anchor) {
      openContextMenu(anchor, id, [
        { action: 'editShare', label: '编辑', icon: '#i-edit' },
        { action: 'rotateShare', label: '重置共享码', icon: '#i-refresh' },
        { action: 'deleteShare', label: '停止共享', icon: '#i-trash', danger: true },
      ]);
      return;
    }
    if (action === 'menuLink' && anchor) {
      openContextMenu(anchor, id, [
        { action: 'editLink', label: '编辑', icon: '#i-edit' },
        { action: 'testLink', label: '测试连接', icon: '#i-link' },
        { action: 'deleteLink', label: '删除', icon: '#i-trash', danger: true },
      ]);
    }
  } catch (error) {
    toast(cleanError(error), 'error');
  }
}

/* ------------------------------------------------------------- data loading */

async function refreshState(force = false) {
  try {
    app.data = await call('getState');
    setOnline(true);
    const mode = app.data && app.data.settings && app.data.settings.theme;
    if (mode && !app.settingsDraft && mode !== app.themeMode) applyTheme(mode);
    renderAll(force);
  } catch {
    setOnline(false);
  }
}

async function refreshLogs() {
  try {
    const entries = await call('getLogs', app.lastSeq);
    if (!Array.isArray(entries) || !entries.length) return;
    for (const entry of entries) {
      app.lastSeq = Math.max(app.lastSeq, Number(entry.seq) || 0);
      app.logs.push(entry);
    }
    if (app.logs.length > 1000) app.logs = app.logs.slice(-1000);
    if (!app.logsPrimed) {
      app.logsPrimed = true;
    } else if (app.view !== 'logs') {
      app.unread = true;
    }
    renderLogs();
    renderUnread();
  } catch {
    /* the next tick retries */
  }
}

/* ------------------------------------------------------------------ events */

$('#btnPrimary').addEventListener('click', () => {
  if (app.view === 'receive') openShareForm();
  else if (app.view === 'send') openLinkForm();
});

$('#btnSettings').addEventListener('click', openSettings);

function flushPendingCards() {
  if (app.sharePending) renderShares();
  if (app.linkPending) renderLinks();
}

$('#shareList').addEventListener('mouseleave', flushPendingCards);
$('#shareList').addEventListener('focusout', () => setTimeout(flushPendingCards, 0));
$('#linkList').addEventListener('mouseleave', flushPendingCards);
$('#linkList').addEventListener('focusout', () => setTimeout(flushPendingCards, 0));

$$('.nav-item').forEach((button) => {
  button.addEventListener('click', () => navigate(button.dataset.view));
});

$('#logFilters').addEventListener('click', (event) => {
  const button = event.target.closest('[data-filter]');
  if (!button) return;
  app.filter = button.dataset.filter;
  $$('#logFilters .chip').forEach((chip) => chip.classList.toggle('active', chip === button));
  renderLogs();
});

$('#btnClearLogs').addEventListener('click', () => {
  app.logs = [];
  app.logsSignature = '';
  renderLogs();
  toast('已清空');
});

$('#modalCancel').addEventListener('click', () => closeModal(false));
$('#modalClose').addEventListener('click', () => closeModal(false));
$('#modalBackdrop').addEventListener('mousedown', (event) => {
  if (event.target === $('#modalBackdrop')) closeModal(false);
});

$('#modalOk').addEventListener('click', async () => {
  if (!app.modal || !app.modal.onOk) return;
  const button = $('#modalOk');
  button.disabled = true;
  try {
    const result = await app.modal.onOk();
    if (result === false) return;
    closeModal(true);
  } catch (error) {
    showFormError(cleanError(error));
  } finally {
    button.disabled = false;
  }
});

document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape') {
    if (!$('#modalBackdrop').classList.contains('hidden')) closeModal(false);
    else closeContextMenu();
  }
  if (event.key === 'Enter' && !$('#modalBackdrop').classList.contains('hidden')) {
    const target = event.target;
    if (target && (target.tagName === 'TEXTAREA' || target.tagName === 'BUTTON')) return;
    if (target && target.tagName === 'INPUT') {
      event.preventDefault();
      $('#modalOk').click();
    }
  }
});

document.addEventListener('click', async (event) => {
  if (app.menu && !app.menu.contains(event.target)) closeContextMenu();

  const copyInfo = event.target.closest('[data-copy-info]');
  if (copyInfo) {
    event.preventDefault();
    const value = copyInfo.closest('.info-row')?.querySelector('code')?.textContent || '';
    try {
      await call('copyText', value);
      toast('已复制');
    } catch (error) {
      toast(cleanError(error), 'error');
    }
    return;
  }

  const addRule = event.target.closest('[data-add-exclude]');
  if (addRule) {
    event.preventDefault();
    addExcludeRow('');
    return;
  }

  const removeRule = event.target.closest('[data-remove-exclude]');
  if (removeRule) {
    event.preventDefault();
    removeRule.closest('.exclude-row')?.remove();
    return;
  }

  const browseButton = event.target.closest('[data-browse]');
  if (browseButton) {
    event.preventDefault();
    browse(browseButton.dataset.browse).catch((error) => toast(cleanError(error), 'error'));
    return;
  }

  const themeOption = event.target.closest('[data-theme-opt]');
  if (themeOption) {
    event.preventDefault();
    if (!app.settingsDraft) return;
    app.settingsDraft.theme = themeOption.dataset.themeOpt;
    applyTheme(app.settingsDraft.theme);
    syncSettingsControls();
    return;
  }

  const closeOption = event.target.closest('[data-close-opt]');
  if (closeOption) {
    event.preventDefault();
    if (!app.settingsDraft) return;
    app.settingsDraft.closeAction = closeOption.dataset.closeOpt;
    syncSettingsControls();
    return;
  }

  const menuTrigger = event.target.closest('[data-action="menuShare"], [data-action="menuLink"]');
  if (menuTrigger) {
    event.preventDefault();
    handleAction(menuTrigger.dataset.action, menuTrigger.dataset.id, menuTrigger);
    return;
  }

  const trigger = event.target.closest('[data-action]');
  if (!trigger) return;
  event.preventDefault();
  handleAction(trigger.dataset.action, trigger.dataset.id, trigger);
});

/* --------------------------------------------------------------------- boot */

(async function boot() {
  app.view = currentView();
  try {
    app.info = await call('appInfo');
    const versionEl = $('#settingsVersion');
    if (versionEl) versionEl.textContent = `v${app.info.version}`;
    document.title = `Handoff v${app.info.version}`;
  } catch {
    /* keep default */
  }
  renderAll();
  await refreshState();
  await refreshLogs();
  setInterval(refreshState, 1600);
  setInterval(refreshLogs, 1200);
})();
