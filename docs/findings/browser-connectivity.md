# 浏览器连通性：网页访问本机 Agent

验证日期：2026-12-04

网页通过 `fetch` 和 `WebSocket` 访问 `127.0.0.1:17521` 上的 Agent。各浏览器对“公网页面访问本机地址”的限制不同（混合内容、私有网络访问 / 本地网络访问提示），本文记录已验证的情况，并列出还需要在真实环境补测的项目。

## 本机已测

环境：Ubuntu（WSL2 + WSLg），Playwright 驱动的 headless Chromium 159.0.8154.6，页面来自 `http://localhost:5500/examples/basic/`（`pnpm example`），Agent 为 `--debug` 构建，监听 `127.0.0.1:17521`。

| 项目 | 结果 |
| --- | --- |
| `GET /v1/ping`（跨源 fetch） | 200 |
| `POST /v1/auth/request`（预检后的 JSON POST） | 200（来源已预先写入允许列表，未经过弹窗） |
| `GET /v1/printers`（带 `Authorization` 头） | 200 |
| `POST /v1/preview` | 200，`application/pdf`，内容以 `%PDF-` 开头；模板预览 `pages=1 size_mm=100.0x150.0` |
| `POST /v1/jobs` | 202 |
| WebSocket `ws://127.0.0.1:17521/v1/ws?token=…` | 连接成功。WebSocket 上收到 `printing`、`failed` 两条任务消息；页面显示的 `rendering` 来自 WebSocket 建立后 SDK 补查的 `GET /v1/jobs/<id>` 响应，不是 WebSocket 消息。本机无 CUPS，任务按预期失败，错误为中文 |
| 控制台警告 | 没有任何关于私有网络访问或本地网络访问的警告或错误 |

说明与局限：

- 这只覆盖了“`http://localhost` 页面 → `http://127.0.0.1`”这一种情况。它对浏览器来说属于同属本机的访问，不能代表公网 HTTPS 页面的情形。
- 为了绕过 Agent 的授权弹窗（无法在无人值守时点击原生窗口），测试前往 `~/.config/io.github.if0rget.prt4web/allowed-origins.json` 预置了 `http://localhost:5500`，测试后已删除。弹窗本身的流程未在本次浏览器测试中覆盖。
- headless Chromium 不在 `<iframe>` 里渲染 PDF（没有内置 PDF 查看器），所以示例页的预览框在截图里是空的；预览响应的 PDF 内容已另行保存并用 `pdfinfo`、`pdftoppm` 检查，中文、图片、二维码和 Code128 都正常。真实浏览器里 iframe 的显示需人工确认。
- 未测 Firefox、Safari、Edge，也没测过 HTTPS 公网页面。

## 待人工补测的矩阵

每格填：通过 / 失败 / 需要用户操作（并写明弹出的提示和点了什么）。

| 浏览器（版本、系统） | HTTPS 公网页面 → HTTP fetch | HTTPS 公网页面 → WebSocket（`ws://`） |
| --- | --- | --- |
| Chrome |  |  |
| Edge |  |  |
| Firefox |  |  |
| Safari |  |  |

### 测试步骤

准备：在目标机器上启动 Agent（见根目录 README“本地开发”）。需要一个能从浏览器访问的 HTTPS 公网页面来承载示例页：把 `examples/basic/` 和 `packages/sdk/dist/index.global.js` 部署到任意 HTTPS 静态托管（例如 GitHub Pages），保持相对路径 `../../packages/sdk/dist/index.global.js` 不变，或把脚本路径改成实际位置。同时确认 Agent 的允许列表（`allowed-origins.json`）里没有被测试的 HTTPS 来源，否则不会出现授权弹窗。

每个浏览器依次做：

1. 打开 HTTPS 页面，打开开发者工具的“控制台”和“网络”面板。
2. 观察是否出现浏览器自身的权限提示（例如 Chrome 的“访问本地网络上的其他应用和设备”、Safari / Firefox 的混合内容拦截提示）；记录文字，必要时点允许。
3. 页面会先请求授权，Agent 弹出授权窗口；点“允许”。随后页面应显示“已连接 Agent”。记录从打开页面到连接成功是否需要额外操作。
4. **HTTP fetch**：确认网络面板里 `GET http://127.0.0.1:17521/v1/ping`、`POST /v1/auth/request`、`GET /v1/printers` 成功（状态 200），且控制台没有混合内容或 CORS 错误。点两个“预览”，确认返回 200 的 PDF。
5. **WebSocket**：点“打印”，在网络面板的 WS 标签页里确认 `ws://127.0.0.1:17521/v1/ws` 连接成功并收到任务消息。若 WebSocket 被拦截，页面应退化为轮询（`GET /v1/jobs/<id>`），状态文字仍应更新；记录是哪种方式。
6. 记录失败时控制台的完整报错，以及浏览器版本、操作系统。

补充：若某浏览器拦截了 `ws://`、`http://127.0.0.1`，再试 `http://localhost`；这些结果决定本机 HTTPS / WSS 端口（导入证书后在 `17531`～`17533` 上提供，见 [用 HTTPS 访问 prt4web](../https.md)）是否必须作为默认路径。
