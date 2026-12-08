# src-tauri — Tauri 应用层

将已验证的三部分接成可运行应用：

1. **hiprint-core** 的 socket.io 服务端 + 事件分发（`news` / `render-*` /
   `getPrintStatus` / ipp 等全部协议面）
2. **hiprint-platform** 的 Windows 平台实现（打印 / 打印机数据 / machineId /
   地址 / GDI 假脱机）
3. **五个 webview 窗口**跑从 Electron 迁移来的页面（`web/`），每页注入：
   - `__HIPRINT_CONFIG__`（配置快照，store 同步读取的数据源）
   - `__HIPRINT_PLATFORM__` / `__HIPRINT_VERSION__`
   - `web/shim/hiprint-shim.js`（require 白名单 + ipc/store 桥接）

## 命令面（renderer shim → Rust）

| 命令 | shim 调用方 | 语义 |
|---|---|---|
| `ipc_send(channel, args)` | `ipcRenderer.send` | 事件型；`getMachineId`/`getAddress`/`openSetting`/`notification` 已实现，其余记日志 |
| `ipc_invoke(channel, args)` | `ipcRenderer.invoke` | `config_snapshot` 已实现 |
| `store_set/delete/clear` | `electron-store` 写路径 | 更新快照 + 保存 config.json |

事件回流（Rust → 页面）用 Tauri `emit`，payload 为 Electron 参数数组，shim
展开回 `(event, ...args)` 签名。

## 当前状态 / 已知缺口

- 渲染链路（`Platform::print` 的 html→PDF）在 `lib.rs` 中暂时返回"尚未接入"，
  WebView2 PrintToPdf 的 Tauri 集成（`with_webview` 拿 controller）是下一步；
  协议错误路径已经完全正确（客户端会收到正常的 `error` 回调）。
- `render.html` 的插件脚本路径仍是 `../plugin/...`（tauri:// 下会走加载失败
  分支弹"插件加载错误"），等自定义 URI scheme 接入。
- 窗口宽高用 inner_size 近似 Electron 的 content size。
