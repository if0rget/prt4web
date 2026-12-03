# Linux 上用 WebKitGTK 把 HTML 转成 PDF：验证结论

验证日期：2026-12-04
环境：Ubuntu（WSL2 + WSLg），WebKitGTK（webkit2gtk-4.1）2.52.6，GTK 3.24.52，Tauri 2.13.0，wry 0.58.2，webkit2gtk crate 3.1.0。

## 结论

**可行。** 在 Agent 自己的 WebKitGTK 网页视图里，可以不弹任何对话框、不显示任何窗口地把 HTML 打印成 PDF，纸张大小、方向、边距和分页都能控制。

实现方式：每次渲染新建一个不可见窗口（`visible(false)`），从自定义协议 `prtdoc://<id>/` 加载文档；加载完成后用 `webkit2gtk::PrintOperation` 配合 GTK 的 `PageSetup` / `PrintSettings`（打印机选 GTK 的文件打印机、格式 `pdf`、输出到临时文件，见下文“文件打印机的名字随语言变化”）调用 `print()`（不是 `run_dialog()`），等 `finished` / `failed` 信号后读出 PDF。

## 实测结果

| 项目 | 结果 |
| --- | --- |
| 不可见窗口能否出 PDF | 能。`visible(false)` 的窗口直接可用，不需要移到屏幕外或设透明度 |
| 是否弹出窗口或对话框 | 否 |
| 纸张大小 100×150 mm | `size_mm=99.8x149.9`（见下文“纸张尺寸取整”） |
| 横向 | 宽高互换后作为纸张大小，得到 `149.9x99.8` |
| A4（210×297） | `209.9x297.0` |
| 边距 | 准确：边距 25 mm 时正文起点比边距 0 时右移、下移 70.87 pt = 25.0 mm |
| 自动分页 | 200 个段落：纵向 17 页，横向 26 页 |
| `break-after: page` / `page-break-after: always` | 生效（3 段内容各占一页） |
| 背景色 | 默认会打印（WebKit 的 `print-backgrounds` 默认开启） |
| 中文 | 正常，使用系统字体 |
| http 图片和样式表 | 能加载（文档所在的 `prtdoc` 被注册为安全上下文，但 http 图片和样式表没有被混合内容规则拦下） |
| 单次耗时 | 首次约 0.9 s（启动网页进程），之后 0.15–0.7 s |
| 并发 | 同时 3 个请求时只有 2 个在渲染，第 3 个排队，全部成功 |
| 超时 | 文档里 `while(true){}`：30 秒后返回 500「HTML 渲染超时：30 秒内没有完成」，卡死的网页进程被结束，之后的请求照常成功 |

## 需要知道的限制

- **纸张尺寸取整**：WebKit 输出的 PDF 页面尺寸是整数磅（pt）。100 mm = 283.46 pt 会变成 283 pt（99.8 mm），误差不超过 1 pt（0.35 mm）。对标签打印影响可以忽略，但不是精确到 0.1 mm。
- **CSS `@page` 的 `size` 和 `margin` 不起作用**：纸张和边距以请求里的 `page` 为准（实测 `@page { size: A4; margin: 0 }` 被忽略）。要无边距请传 `marginMm: 0`。
- **`body` 默认有 8px 外边距**：即使 `marginMm: 0`，正文也会离纸边约 2.1 mm；需要贴边时在文档里写 `body { margin: 0 }`。
- **打印时机是页面 `load` 事件**：图片、样式表、字体等在 `load` 之前加载完的内容都会出现在 PDF 里；`load` 之后才由脚本（例如 `setTimeout`、异步请求）生成的内容不保证出现。需要脚本生成内容（条码库等）时应在 `load` 之前同步完成。
- **字体**：用系统已安装的字体；中文需要系统有 CJK 字体（例如 Noto CJK），否则会显示为方块。也可以在文档里用 `@font-face` 从 http/https 加载。
- **不能用的东西**：`file:` 地址的图片、样式和页面（被拦截）；`<iframe>`（被拦截）；`window.open`、`alert` / `confirm` / `prompt`、`window.print()`（不弹出，`confirm` 返回 false）；脚本发起的任何网络请求（`fetch`、XHR、WebSocket、EventSource、`sendBeacon`、`<a ping>`，被 CSP `connect-src 'none'` 拦截）；表单提交。
- **PDF 体积**：WebKitGTK 2.52 通过 Skia 的 PDF 后端输出（PDF 里 `Producer: Skia/PDF`），用到的每个字体文件**整个**嵌入，不做子集化。实测只有英文的页面 384 KB（整个 DejaVu Sans），示例页的中文表格 9.6 MB（整个文泉驿正黑）。这是每种字体一次的固定开销，不随页数增长；我们的代码控制不了它。以后可以考虑在拿到 PDF 后再对字体做子集化。

## 遇到的问题和绕过办法

1. **incognito 窗口从第二个起找不到 `prtdoc` 协议。** 最初给渲染窗口开了 `incognito(true)`，想让每个文档用独立的临时浏览数据。第一次渲染正常，之后都打印出 WebKit 的「The URL can't be shown」错误页。原因：tauri-runtime-wry 在 Linux 上按数据目录记录“已登记的自定义协议”，同一数据目录只登记一次；而 wry 给每个 incognito 窗口新建一个临时浏览上下文，于是从第二个窗口起新上下文里没有 `prtdoc`。
   绕过：不用 incognito，所有渲染窗口共用一个专用数据目录（应用缓存目录下的 `render-webview`，每次启动后首次渲染前清空）；每份文档用自己的源 `prtdoc://<id>/`（id 为 128 位随机数），文档之间读不到彼此的 localStorage 等（实测第二份文档读不到第一份写入的 localStorage）。
   但 http/https 子资源的 Cookie 是按目标网站保存的，与文档的源无关：共用数据目录时，渲染 A 加载的图片收到的 `Set-Cookie`，渲染 B 再请求同一网站时会带上（修复前实测：本机测试服务器在渲染 B 的样式表请求里收到了渲染 A 时设置的 `sid=SECRET123`）。因此渲染窗口的 Cookie 策略设为“从不接受”，并关闭持久凭据存储（libsecret）；修复后同样的测试里服务器收不到任何 Cookie。
   同时增加了 `load-failed` 处理：文档加载失败时直接报错，不会把错误页当成结果打印出来。
2. **Tauri 会往所有网页注入 `__TAURI_INTERNALS__` 和 `ipc` 消息通道**，包括渲染窗口（实测最初 `typeof __TAURI_INTERNALS__` 为 `object`）。渲染窗口不在任何 capability 里，调用本来就会被拒绝；为了让文档完全接触不到，加载文档前清空该网页视图的注入脚本并注销 `ipc` 通道。之后 `typeof window.__TAURI__ + typeof window.__TAURI_INTERNALS__` 为 `undefinedundefined`，`window.webkit.messageHandlers.ipc` 也是 `undefined`，文档拿不到调用密钥。
3. **页面脚本可能弹出界面。** 不可见窗口里的 `alert()`、`window.print()` 默认仍会弹出 GTK 对话框；通过 `script-dialog`、`print`、`permission-request`、`run-file-chooser` 信号全部吞掉或拒绝。这些拦截在加载文档之前装好（窗口先加载 `about:blank`）。
4. **死循环的网页进程。** 超时或请求被取消时，先结束该窗口的网页进程再销毁窗口；实测取消后网页进程、临时目录和内存里的文档都立即消失。

5. **文件打印机的名字随语言变化。** 不弹对话框打印时，WebKit 按 `PrintSettings` 里的打印机名在 GTK 的打印机列表里找打印机，找不到就报 “Printer not found”。GTK 的文件打印机是用 `gtk30` 翻译域里的 `_("Print to File")` 命名的：英文环境叫 `Print to File`，中文桌面上叫“打印到文件”。最初写死英文名，按这个机制推断，在中文桌面上 HTML 渲染会因为找不到打印机而失败（这一点是推断，没有实际复现过）。
   现在用 `glib::dgettext("gtk30", "Print to File")` 取名字，和 GTK 自己的查找完全一样；没有译文时得到的就是英文原名。没有找到不经过显示名选择文件打印机的办法：WebKit 不弹对话框打印时只认打印机名。验证：CI 的 Ubuntu 任务装上 `language-pack-gnome-zh-hans`，在 `LANG=zh_CN.UTF-8` 下启动 Agent 渲染中文 HTML（`scripts/ci-e2e.sh`，脚本会先确认 `gtk30` 里确实有这条译文）。

## 安全措施汇总

- 渲染窗口标签是 `render-<id>`，没有任何 capability 匹配它；注入脚本和 `ipc` 通道被撤掉。
- `prtdoc` 协议只把文档交给为它创建的窗口，只认 `prtdoc://<id>/` 这一个地址；设置、授权窗口和其他渲染窗口拿不到。
- 文档响应带 CSP：脚本、样式、图片、字体只允许 http/https/data/blob 和内联；不允许 `file:`、`tauri:`、`ipc:` 等，禁止 iframe 和插件；`connect-src 'none'`，脚本不能自己发请求；`form-action 'none'`。实测 `file:` 的图片、iframe、XHR 和 `tauri://`、`ipc://` 请求均失败，PDF 里没有本机文件内容。
- 加固所需的对象（UserContentManager、WebsiteDataManager、CookieManager、设置）拿不到时，渲染直接失败，不会在没加固的窗口里加载文档。
- 顶层页面不能导航离开自己的文档（实测 `location.href = "file:///etc/hostname"` 被拦下，打印的仍是原文档）；新窗口被拒绝，下载被拒绝。
- 临时 PDF 放在权限为 0700 的独立临时目录里，渲染结束（含超时、取消）后删除。
- 渲染之间不共享 Cookie 和 HTTP 认证状态：不接受 Cookie，不使用、不保存系统里的密码；子资源要求 HTTP 认证（401）时直接取消，不弹登录框（实测：引用一张返回 `401` + `WWW-Authenticate: Basic` 的图片，0.6 秒内正常出 PDF，图片按加载失败处理，请求里没有带凭据）。

## 遗留风险：代替网页读取内网和本机上的图片、样式表

**是什么：** 渲染窗口会加载文档里写的任何 http/https 图片、样式表和字体，并把渲染结果（PDF）交回提交文档的网页。网页自己在浏览器里虽然也能显示这些图片，但读不到它们的像素（跨源限制）；通过 Agent 渲染后，网页拿到的 PDF 里就有这些内容。也就是说，Agent 替网页“看”了它本来看不到的东西。

**谁能利用：** 只有用户已经点过“允许”的网站（来源）。没授权的网站连渲染接口都调用不了。PDF 只返回给提交它的那个来源。

**能读到什么：** 从用户这台电脑能访问到、且**不需要登录**就能拿到的 http/https 图片和样式表的内容（以图像或排版结果的形式出现在 PDF 里），包括公司内网（例如 `http://10.x.x.x/…`、`http://intranet/…`）和本机服务（`http://127.0.0.1:端口/…`）。需要登录的资源拿不到：渲染窗口不带 Cookie、不用保存的密码，HTTP 认证会被取消。iframe 被禁止。Agent 自己的本地接口需要令牌，也读不到。

**本轮修正前更严重：** 之前 CSP 是 `connect-src http: https:`，文档里的脚本可以直接发请求。实测（本机测试服务器，返回 `Access-Control-Allow-Origin: *`）：`fetch`、同步和异步 XHR、`sendBeacon`、`EventSource`、`<a ping>` 全部到达服务器，脚本还读到了 `fetch` 的响应正文，并通过 `new Image().src = "…?" + 正文` 转发出去。也就是说，内网或本机上返回宽松 CORS 头的接口，其响应可以被脚本读出并发往别处，根本不需要 PDF。改成 `connect-src 'none'` 后，同样的文档里这些请求服务器一个都没收到，只收到了 `<img>` 的请求，PDF 照常生成。剩下的就是上面说的图片、样式表、字体这一类子资源；注意子资源的地址本身也能带出数据（例如 `<img src="http://外部/?x=…">`），脚本不能再用 `fetch`/XHR 读接口的响应，但仍然能通过子资源了解内网和本机的情况，并把结果放进子资源地址里带出去：从图片的 `onload`/`onerror`、尺寸和加载耗时判断某个地址和端口是否存在；对返回宽松 CORS 头的图片用 canvas 读出像素；加载内网上的 JSONP 脚本。WebSocket 和 Worker 里的请求按规范也受 `connect-src 'none'` 限制，但这两条没有实测。

**以后可以怎么关掉（及代价）：**

1. 禁止从内网和本机地址加载子资源（只允许公网 http/https）。WebKitGTK 的界面进程拦不了子资源请求，只能：
   - 写一个 WebKit 网页进程扩展（web extension，`send-request` 信号里按地址拦截）：要额外编译、随程序分发一个 `.so`，且要处理 DNS 解析后才知道是内网地址的情况（DNS 重绑定）；
   - 或给渲染窗口配一个本地代理（Tauri 支持 `proxy_url`），在代理里按解析后的地址拦截：要在 Agent 里实现一个 HTTP/HTTPS（CONNECT）代理。
   代价：会挡住正当使用内网图片服务器的打印场景，需要提供“允许的内网地址”设置。
2. 只允许 `data:` / `blob:` 内嵌资源（CSP 去掉 `http:` / `https:`）：实现最简单，但网页必须把图片、字体都内嵌进 HTML，和“打印文档引用外部图片、字体”的现有约定冲突。
3. 维持现状：依赖“只有用户授权过的网站能用”这道门槛，并在授权窗口里说明授权意味着什么。

## 网页进程没有沙箱

渲染窗口的 WebKit 网页进程（`WebKitWebProcess`）**没有运行在沙箱里**。实测（WebKitGTK 2.52.6，本机装有 `/usr/bin/bwrap`）：渲染期间网页进程是 Agent 进程的直接子进程，没有 `bwrap` 父进程；它和 Agent 在同一个用户命名空间和网络命名空间里，`NoNewPrivs` 为 0，`Seccomp` 为 0。原因：webkit2gtk-4.1 这一代 API 里沙箱默认关闭，要在创建第一个网页进程之前调用 `webkit_web_context_set_sandbox_enabled(TRUE)` 才会开启，而 wry 0.58.2 创建 `WebContext` 时没有调用它，Tauri 也没有提供这个选项。

影响：如果文档里的内容能利用 WebKit 的漏洞，拿到的是 Agent 用户的完整权限。上面的 CSP、导航拦截等措施只约束正常的网页行为，挡不住引擎漏洞。本轮不改动；开启沙箱需要在 wry 创建上下文时设置，或在 Agent 里自己创建渲染窗口用的 `WebContext`，留作后续工作。
