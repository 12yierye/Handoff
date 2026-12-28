# Handoff 2

组网内的实时文件直送。**Handoff 2.0** 已迁移到 **Tauri 2 + Rust**，保留原有 HTML/CSS/JS 界面与使用方式，体积更小、启动更快；日志相关能力由 [Bit-Logger](https://github.com/12yierye/Bit-Logger) 提供，Handoff 继续专注通用文件传输。

## 使用

- **接收**：选择一个文件夹共享，生成 8 位共享码（`XXXX-XXXX`），发给对方。每个共享目录一个短码，默认启用且不能关闭；只能“重置共享码”或停止共享。
- **发送**：添加同步 → 填写设备地址（IP，可带端口）→ 输入对方共享码 → 选择本地文件夹。
- 共享码由指定 IP 的 Handoff 直接解析，不再使用旧版的长共享码；**Handoff 1.x 与新协议不互通**，多台设备请统一升级到 2.0。
- 卡片「⋯」可编辑、重置共享码或停止共享；更新请在左下角「设置 → 检查更新」。
- 默认关闭窗口最小化到托盘继续同步；可在「设置」里改成直接退出、切换主题、修改设备名称。
- 第一次运行需要让 Windows 防火墙放行；默认端口 8787。

## 更新检查

设置里有「检查更新」：启动后 24 小时内静默检查一次，也可手动检查。从 GitHub Releases 获取版本，下载按 GitHub → 自定义镜像 → 内置镜像顺序回退，校验 SHA-256 后打开安装包所在文件夹，由你运行安装。

内置 3 个镜像站，可在设置中增加自定义镜像和 HTTP 代理（默认留空）。

## 冲突保护

共享可开启「保护本地修改」：

- 本地未修改：正常接收远端覆盖。
- 本地已修改且远端版本不同：保留本地文件，远端版本另存到 `%APPDATA%\Handoff\conflicts\<shareId>\`。
- `log-data.json` 冲突时按记录 `id` 与 `updatedAt` 自动合并。
- 远端删除遇到本地已修改文件时保留本地。

## 协议

- 共享码：8 位大写字母与数字（去除易混淆字符），格式 `XXXX-XXXX`。
- `POST /api/v1/resolve`：提交共享码换取共享信息与写入凭证。
- `/api/v1/shares/{shareId}/{ping|manifest|mkdir|rmdir|rename|file}`：读取清单、上传、下载（`GET file?path=`）、删除等。
- 默认端口 8787。

## 数据目录

`%APPDATA%\Handoff\`：`config.json`、`handoff.log`、`baselines/`、`conflicts/`、`link-index-*.json`。升级后沿用原数据目录。

## 开发

需要 Rust（MSVC 或 GNU 工具链）与 Node.js 20+：

```powershell
npm install
npm run dev
npm run build
```

安装包输出到 `src-tauri\target\release\bundle\nsis\`。旧 `electron/` 与 `tests/` 仅作迁移前参考，不再参与构建。

## 许可

MIT
