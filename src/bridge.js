(function () {
  'use strict';
  // Tauri 环境下把原来的 Electron preload API 映射到 invoke 命令。
  if (window.handoff) return;
  const tauri = window.__TAURI__;
  if (!tauri || !tauri.core || !tauri.core.invoke) {
    console.error('Handoff bridge: 未找到 Tauri 运行时');
    return;
  }
  const invoke = tauri.core.invoke;
  window.handoff = {
    getState: () => invoke('get_state'),
    getLogs: (since) => invoke('get_logs', { since }),
    appInfo: () => invoke('app_info'),
    pickFolder: (options) => invoke('pick_folder', { options: options || {} }),

    createShare: (payload) => invoke('create_share', { payload }),
    updateShare: (shareId, payload) => invoke('update_share', { shareId, payload }),
    deleteShare: (shareId) => invoke('delete_share', { shareId }),
    rotateShare: (shareId) => invoke('rotate_share', { shareId }),
    openShare: (shareId) => invoke('open_share', { shareId }),

    createLink: (payload) => invoke('create_link', { payload }),
    updateLink: (linkId, payload) => invoke('update_link', { linkId, payload }),
    toggleLink: (linkId, enabled) => invoke('toggle_link', { linkId, enabled }),
    deleteLink: (linkId) => invoke('delete_link', { linkId }),
    syncLink: (linkId) => invoke('sync_link', { linkId }),
    testLink: (linkId) => invoke('test_link', { linkId }),
    mkdirRemote: (linkId, rel) => invoke('mkdir_remote', { linkId, rel }),

    updateSettings: (payload) => invoke('update_settings', { payload }),
    openDataDir: () => invoke('open_data_dir'),

    copyText: (text) => invoke('copy_text', { text: String(text == null ? '' : text) }),

    checkUpdate: () => invoke('check_update'),
    downloadUpdate: (assetName, assetUrl, shaUrl) =>
      invoke('download_update', { assetName, assetUrl, shaUrl }),
  };
})();
