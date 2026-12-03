# M1-a：Linux 端到端链路 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 Linux 上打通"网页 → JS SDK → 本地 Agent → PDF → CUPS 出纸"的完整链路，平台相关部分留出接口，供后续 Windows、macOS 计划接入。

**Architecture:** Rust 工作区分四个库：模板（prt-core）、渲染（prt-render）、出纸（prt-print）、本地服务（prt-server），都不依赖 Tauri，可以单独测试。Tauri 应用（apps/agent）只做外壳：托盘、授权弹窗、设置页、HTML 转 PDF，并把这些能力通过 trait 注入 prt-server。所有打印内容先变成 PDF，预览和打印用同一份字节。

**Tech Stack:** Rust（axum、tokio、skia-safe、serde）、Tauri 2、Vue 3 + Vite + TypeScript、pnpm、vitest、tsup、CUPS 命令行（`lp`、`lpstat`）。

**Spec:** `docs/milestones.md` 的 M1 一节；`docs/tech-selection.md`。

## 范围说明

M1 拆成三份计划，每份都能独立产出可运行的软件：

- **M1-a（本计划）**：Linux 全链路 + 三平台 CI 能编译通过。开发机是 WSL2 Ubuntu，这部分可以在本机完成和验证。
- **M1-b（另写）**：Windows。PDFium 渲染到打印机 DC、WebView2 `PrintToPdf`、安装包。需要 Windows 环境和真实打印机。
- **M1-c（另写）**：macOS。WKWebView 转 PDF、隐藏 Dock 图标、签名。出纸复用本计划的 CUPS 后端。

相对规格的三处调整（需要确认）：

1. **HTML 是独立的任务类型，不是模板里的打印项。** 一次任务要么是模板（原生打印项），要么是整份 HTML 文档。把 HTML 嵌进模板页面需要 PDF 合成，放到 M2。
2. **条码先用纯 Rust 库**（`qrcode`、`barcoders`），支持 QR、Code128、EAN-13。Zint 需要 C 工具链和三平台构建，等 M2 需要更多码制时再换，接口不变。
3. **图片只接受 data URL**。让 Agent 去抓任意网址会带来安全问题；SDK 负责在浏览器里把网址转成 data URL。

## Global Constraints

- 不锁 Rust 版本：不建 `rust-toolchain.toml`，`Cargo.toml` 里不写 `rust-version`。
- 依赖版本用 `cargo add` / `pnpm add` 取当前最新稳定版，不手写版本号；Tauri 用 2.x。
- 提交 `Cargo.lock` 和 `pnpm-lock.yaml`。
- 协议 Apache-2.0；新增依赖的协议必须与之兼容（MIT、BSD、Apache 可以；GPL、LGPL 静态链接不可以）。
- 长度单位一律是毫米（mm），字号是磅（pt）。换算：1mm = 72/25.4 pt。
- 本地服务只绑定 `127.0.0.1`，端口依次尝试 `17521`、`17522`、`17523`。
- 导入了证书时，另外在 `17531`、`17532`、`17533` 上提供 HTTPS 和 WSS，同样只绑定 `127.0.0.1`；HTTP 端口照常保留。
- JSON 字段名用 camelCase。
- 用户可见的文字用中文；代码标识符和提交信息前缀用英文（`feat:`、`test:`、`docs:`、`chore:`）。
- 直接在 `main` 上提交，不开功能分支。
- 平台相关代码必须放在 `#[cfg]` 之后，未实现的平台返回 `Unsupported` 错误，保证三平台都能编译。

## Review Focus

1. **字体缺字**：模板指定了不存在的字体，或字体里没有中文字形。应回退到系统字体正常显示，不能报错或出豆腐块。（Task 2）
2. **打印机名不合法**：名字不在列表里，或以 `-` 开头冒充命令行参数。应返回 `PrinterNotFound`，不能调用 `lp`。（Task 4）
3. **来源伪造**：`Origin: null`、没有 `Origin`、`Host` 不是回环地址（DNS 重绑定）。都应返回 403。（Task 5）
4. **同一来源并发请求授权**：页面同时发两次授权请求。用户只应看到一个弹窗，两个请求得到同一个结果。（Task 5）
5. **畸形或超大的内容**：请求体超过 20MB、页面尺寸为 0 或负数、数值是 NaN、打印项几千个。应返回 413 或 422，并指出出错的字段，不能让 Agent 崩溃或卡死。（Task 1、Task 6）

---

## 文件结构

```
Cargo.toml                    工作区
package.json                  根脚本
pnpm-workspace.yaml
crates/
  prt-core/src/
    lib.rs                    导出
    template.rs               模板与任务内容的类型（serde）
    validate.rs               校验与上限
    units.rs                  mm ↔ pt ↔ px
  prt-render/src/
    lib.rs                    render_pdf / render_png
    draw.rs                   把模板画到 Skia Canvas
    text.rs                   字体解析与回退、段落排版
    image.rs                  data URL 解码
    barcode.rs                条码编码成模块矩阵
  prt-print/src/
    lib.rs                    PrintBackend trait、类型、default_backend()
    runner.rs                 CommandRunner trait 与真实实现
    cups.rs                   CUPS 命令行后端（unix）
    unsupported.rs            其他平台的占位后端
  prt-server/src/
    lib.rs                    router()、serve()、ServerDeps
    security.rs               Host/Origin 校验、CORS、令牌
    allowlist.rs              已授权来源的持久化
    auth.rs                   授权请求（含并发去重）
    jobs.rs                   任务存储、执行管线、状态广播
    routes.rs                 各接口处理函数
    ws.rs                     WebSocket 推送
    tls.rs                    证书检查与 HTTPS 监听
tools/pdfinfo/src/main.rs     打印 PDF 页数和页面尺寸（mm），验证用
apps/agent/
  src-tauri/src/
    main.rs / lib.rs          启动、托盘、插件、启动服务
    authorizer.rs             用弹窗实现 Authorizer
    commands.rs               给设置页和授权页用的命令
    html2pdf/mod.rs           HtmlRenderer 实现与平台分发
    html2pdf/linux.rs         WebKitGTK 实现
    html2pdf/unsupported.rs   其他平台占位
  src/                        Vue：AuthorizeView.vue、SettingsView.vue
packages/sdk/src/
    index.ts                  connect() 与导出
    client.ts                 Client 类
    errors.ts                 错误类型
    types.ts                  与服务端一致的类型
examples/basic/index.html     示例页
.github/workflows/ci.yml
docs/findings/                原型结论
```

---

### Task 1：工作区与模板类型（prt-core）

**Files:**
- Create: `Cargo.toml`、`package.json`、`pnpm-workspace.yaml`
- Create: `crates/prt-core/Cargo.toml`、`crates/prt-core/src/{lib,template,validate,units}.rs`
- Test: `crates/prt-core/tests/template.rs`

**Interfaces:**
- Produces:

```rust
// units.rs
pub const PT_PER_MM: f32 = 72.0 / 25.4;
pub fn mm_to_pt(mm: f32) -> f32;

// template.rs —— 全部 #[serde(rename_all = "camelCase")]
pub struct Template { pub version: u32, pub page: Page, pub items: Vec<Item> }
pub struct Page { pub width: f32, pub height: f32, #[serde(default)] pub orientation: Orientation }
pub enum Orientation { Portrait /*默认*/, Landscape }   // 序列化为 "portrait" / "landscape"
impl Page { pub fn size_mm(&self) -> (f32, f32) }       // landscape 时交换宽高

#[serde(tag = "type", rename_all = "camelCase")]
pub enum Item {
    Text    { x, y, width, height: f32, text: String, font_family: String /*默认""*/,
              font_size: f32 /*默认 10*/, bold: bool /*默认 false*/, align: Align /*默认 Left*/, color: String /*默认 "#000000"*/ },
    Image   { x, y, width, height: f32, src: String },            // 等比缩放，居中放进框内
    Barcode { x, y, width, height: f32, format: BarcodeFormat, value: String },
    Line    { x1, y1, x2, y2: f32, stroke_width: f32 /*默认 0.2*/, color: String },
    Rect    { x, y, width, height: f32, stroke_width: f32 /*默认 0.2*/, color: String, fill: Option<String> },
}
pub enum Align { Left, Center, Right }
pub enum BarcodeFormat { Qrcode, Code128, Ean13 }                 // "qrcode" / "code128" / "ean13"

#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Content {
    Template { template: Template },
    Html { html: String, page: HtmlPage },
}
pub struct HtmlPage { pub width: f32, pub height: f32, pub orientation: Orientation, pub margin_mm: f32 /*默认 10*/ }

// validate.rs
pub struct ValidationError { pub path: String, pub message: String }   // path 形如 "template.items[2].width"
pub fn validate(content: &Content) -> Result<(), ValidationError>;
pub fn parse_color(s: &str) -> Option<[u8; 4]>;   // 接受 "#rgb"、"#rrggbb"、"#rrggbbaa"
```

校验规则（返回遇到的第一个错误）：
- `version` 必须是 1
- 页面宽高：有限数，大于 0，不超过 5000
- 打印项不超过 2000 个
- 坐标和尺寸：有限数；`width`、`height`、`strokeWidth` 不小于 0；`fontSize` 在 (0, 500]
- `color`、`fill` 能被 `parse_color` 解析
- `Image.src` 以 `data:image/png;base64,` 或 `data:image/jpeg;base64,` 开头
- `Barcode.value` 非空；`ean13` 的值是 12 或 13 位数字
- `Html.html` 非空；`marginMm` 不小于 0 且两倍边距小于页面的宽和高

- [ ] **Step 1：建工作区。** 根 `Cargo.toml` 的 `members = ["crates/*", "tools/*", "apps/agent/src-tauri"]`（后两项的目录在后续任务创建，本任务先只列 `crates/*`），`resolver = "2"`，`[workspace.package]` 里写 `edition = "2021"`、`license = "Apache-2.0"`，不写 `rust-version`。`pnpm-workspace.yaml` 的 `packages: ["packages/*", "apps/*"]`。

- [ ] **Step 2：写失败的测试** `crates/prt-core/tests/template.rs`

```rust
use prt_core::*;

const SAMPLE: &str = r##"{"kind":"template","template":{"version":1,
  "page":{"width":100,"height":150},
  "items":[
    {"type":"text","x":5,"y":5,"width":60,"height":8,"text":"你好"},
    {"type":"barcode","x":5,"y":20,"width":30,"height":30,"format":"qrcode","value":"abc"},
    {"type":"rect","x":1,"y":1,"width":98,"height":148,"color":"#000"}
  ]}}"##;

#[test] fn parses_sample_with_defaults() {
    let c: Content = serde_json::from_str(SAMPLE).unwrap();
    let Content::Template { template } = c else { panic!() };
    assert_eq!(template.items.len(), 3);
    let Item::Text { font_size, color, .. } = &template.items[0] else { panic!() };
    assert_eq!(*font_size, 10.0);
    assert_eq!(color, "#000000");
}
#[test] fn landscape_swaps_size() {
    let p: Page = serde_json::from_str(r#"{"width":100,"height":150,"orientation":"landscape"}"#).unwrap();
    assert_eq!(p.size_mm(), (150.0, 100.0));
}
#[test] fn mm_to_pt_is_exact_for_one_inch() { assert!((mm_to_pt(25.4) - 72.0).abs() < 1e-4); }
#[test] fn sample_is_valid() { validate(&serde_json::from_str(SAMPLE).unwrap()).unwrap(); }
#[test] fn unknown_item_type_fails_to_parse() {
    assert!(serde_json::from_str::<Item>(r#"{"type":"video","x":0,"y":0}"#).is_err());
}
#[test] fn rejects_bad_values_with_path() {
    let cases = [
        (SAMPLE.replace(r#""version":1"#, r#""version":2"#), "template.version"),
        (SAMPLE.replace(r#""width":100"#, r#""width":0"#), "template.page.width"),
        (SAMPLE.replace(r#""width":100"#, r#""width":5001"#), "template.page.width"),
        (SAMPLE.replace(r#""width":60"#, r#""width":-1"#), "template.items[0].width"),
        (SAMPLE.replace(r##""color":"#000""##, r#""color":"red""#), "template.items[2].color"),
        (SAMPLE.replace(r#""value":"abc""#, r#""value":"""#), "template.items[1].value"),
    ];
    for (json, path) in cases {
        let err = validate(&serde_json::from_str(&json).unwrap()).unwrap_err();
        assert_eq!(err.path, path);
    }
}
#[test] fn rejects_too_many_items() {
    let mut c: Content = serde_json::from_str(SAMPLE).unwrap();
    if let Content::Template { template } = &mut c {
        let first = template.items[0].clone();
        template.items = vec![first; 2001];
    }
    assert_eq!(validate(&c).unwrap_err().path, "template.items");
}
#[test] fn rejects_nan() {   // NaN 不能出现在 JSON 里，直接构造
    let c = Content::Html { html: "<p>x</p>".into(),
        page: HtmlPage { width: f32::NAN, height: 100.0, orientation: Orientation::Portrait, margin_mm: 10.0 } };
    assert_eq!(validate(&c).unwrap_err().path, "page.width");
}
#[test] fn colors() {
    assert_eq!(parse_color("#fff"), Some([255, 255, 255, 255]));
    assert_eq!(parse_color("#10203040"), Some([16, 32, 48, 64]));
    assert_eq!(parse_color("red"), None);
}
```

- [ ] **Step 3：运行，确认失败。** `cargo test -p prt-core`，预期编译失败（类型未定义）。
- [ ] **Step 4：实现** 上面 Interfaces 里的类型和函数。所有类型派生 `Debug, Clone, Serialize, Deserialize, PartialEq`。
- [ ] **Step 5：运行，确认通过。** `cargo test -p prt-core`，预期 9 个测试全部通过。
- [ ] **Step 6：提交。** `git commit -m "feat: 工作区骨架与模板类型"`

---

### Task 2：模板渲染成 PDF（prt-render：文本、线、矩形、图片）

**Files:**
- Create: `crates/prt-render/Cargo.toml`、`crates/prt-render/src/{lib,draw,text,image}.rs`
- Create: `tools/pdfinfo/Cargo.toml`、`tools/pdfinfo/src/main.rs`
- Test: `crates/prt-render/tests/render.rs`

**Interfaces:**
- Consumes: `prt_core::{Template, Item, Page, mm_to_pt, parse_color}`
- Produces:

```rust
pub enum RenderError { Font(String), Image(String), Barcode(String), Backend(String) }
pub fn render_pdf(t: &Template) -> Result<Vec<u8>, RenderError>;
/// 光栅化成 RGBA，给测试和将来的缩略图用。
pub fn render_png(t: &Template, px_per_mm: f32) -> Result<Vec<u8>, RenderError>;
// text.rs
/// 按字体名找字体；找不到，或该字体没有字符 ch 的字形，就让系统字体管理器按字符回退。
pub fn resolve_typeface(family: &str, bold: bool, ch: char) -> Option<skia_safe::Typeface>;
```

- `tools/pdfinfo`：`cargo run -p pdfinfo -- file.pdf` 输出 `pages=1 size_mm=100.0x150.0`（用 `lopdf` 读 MediaBox）。

实现要点：
- `draw.rs` 里一个 `draw_template(canvas, t)`，画布坐标单位是 mm；`render_pdf` 用 `canvas.scale(PT_PER_MM)`，`render_png` 用 `canvas.scale(px_per_mm)`。两条路径共用同一份绘制代码，这是预览与出纸一致的保证。
- 文本用 SkParagraph（skia-safe 的 `textlayout` feature），在 `width` 内自动换行，超出 `height` 的部分裁掉。字体集合要启用系统回退。
- 图片等比缩放后居中放进框内。
- 白色背景只在 `render_png` 里填，PDF 不填。

- [ ] **Step 1：添加依赖并确认 Skia 能构建。** `cargo add skia-safe -p prt-render --features textlayout`，再 `cargo build -p prt-render`。预期成功（会下载预编译包）。如果这里失败且 30 分钟内解决不了，停下来报告，不要自行换库。

- [ ] **Step 2：写失败的测试** `crates/prt-render/tests/render.rs`

```rust
use prt_core::*; use prt_render::*;

fn tpl(items: &str) -> Template {
    serde_json::from_str(&format!(r#"{{"version":1,"page":{{"width":100,"height":150}},"items":[{items}]}}"#)).unwrap()
}
/// 取 (x_mm, y_mm) 处的像素，返回 RGBA。
fn px(png: &[u8], x_mm: f32, y_mm: f32) -> [u8; 4] { /* 用 image crate 解码，scale = 8 px/mm */ }
fn dark(p: [u8; 4]) -> bool { p[0] < 80 && p[1] < 80 && p[2] < 80 }
fn white(p: [u8; 4]) -> bool { p[0] > 240 && p[1] > 240 && p[2] > 240 }

#[test] fn pdf_page_size_matches_template() {
    let pdf = render_pdf(&tpl("")).unwrap();
    assert!(pdf.starts_with(b"%PDF"));
    let doc = lopdf::Document::load_mem(&pdf).unwrap();
    assert_eq!(doc.get_pages().len(), 1);
    // MediaBox 宽 283.46pt、高 425.20pt，误差 0.1 以内
}
#[test] fn landscape_page_is_swapped() { /* orientation landscape → MediaBox 宽 425.20、高 283.46 */ }
#[test] fn filled_rect_lands_at_exact_position() {
    let png = render_png(&tpl(r##"{"type":"rect","x":10,"y":10,"width":20,"height":10,"color":"#000","fill":"#000"}"##), 8.0).unwrap();
    assert!(dark(px(&png, 20.0, 15.0)));
    assert!(white(px(&png, 9.0, 15.0)));  assert!(white(px(&png, 31.0, 15.0)));
    assert!(white(px(&png, 20.0, 9.0)));  assert!(white(px(&png, 20.0, 21.0)));
}
#[test] fn line_is_drawn() { /* (10,50)→(90,50) 线宽 1：(50,50) 是深色，(50,48) 是白色 */ }
#[test] fn text_is_drawn_inside_its_box_only() {
    // 文本框 x=10,y=10,w=40,h=10，内容 "中文Abc"，fontSize 20
    // 框内存在深色像素；框外（y 在 25–140 之间）全白
}
#[test] fn long_text_wraps_and_is_clipped_to_box() {
    // 框 w=20,h=20，内容 200 个字：框的下半部有深色像素；y>31 处全白
}
#[test] fn unknown_font_falls_back_and_has_cjk_glyph() {
    let tf = resolve_typeface("NoSuchFont-xyz", false, '中').expect("应回退到系统字体");
    assert_ne!(tf.unichar_to_glyph('中' as i32), 0);
}
#[test] fn image_is_centered_and_keeps_aspect() {
    // 2×1 像素的纯黑 PNG（data URL）放进 20×20 的框：框中心深色，框顶部 y+2 处白色
}
#[test] fn broken_image_is_an_error_not_a_panic() {
    let t = tpl(r#"{"type":"image","x":0,"y":0,"width":10,"height":10,"src":"data:image/png;base64,AAAA"}"#);
    assert!(matches!(render_pdf(&t), Err(RenderError::Image(_))));
}
```

- [ ] **Step 3：运行，确认失败。** `cargo test -p prt-render`
- [ ] **Step 4：实现** `lib.rs`、`draw.rs`、`text.rs`、`image.rs`（条码分支先返回 `RenderError::Barcode("未实现")`）和 `tools/pdfinfo`。
- [ ] **Step 5：运行，确认通过。** `cargo test -p prt-render`。如果 `unknown_font_falls_back_and_has_cjk_glyph` 因本机没有中文字体而失败，执行 `fc-list :lang=zh | head -1` 确认，然后请用户安装 `fonts-noto-cjk`，不要改测试。
- [ ] **Step 6：提交。** `git commit -m "feat: 模板渲染成 PDF（文本、线、矩形、图片）"`

---

### Task 3：条码与二维码（prt-render）

**Files:**
- Create: `crates/prt-render/src/barcode.rs`
- Modify: `crates/prt-render/src/draw.rs`（条码分支）
- Test: `crates/prt-render/tests/barcode.rs`

**Interfaces:**
- Consumes: `prt_core::BarcodeFormat`
- Produces:

```rust
/// 模块矩阵：true 是深色。一维码只有一行。
pub struct Modules { pub width: usize, pub height: usize, pub data: Vec<bool> }
pub fn encode(format: BarcodeFormat, value: &str) -> Result<Modules, RenderError>;
```

实现要点：
- QR 用 `qrcode` crate，纠错等级 M，矩阵四周带 4 个模块的静区；一维码用 `barcoders` crate，左右各带 10 个模块的静区。
- 绘制时把矩阵等比放大后居中放进框内。QR 保持正方形；一维码横向铺满宽度，纵向铺满高度。
- 每个模块画成一个无描边的填充矩形，保持矢量，关闭抗锯齿。
- `ean13` 给 12 位时自动补校验位；给 13 位但校验位不对时返回 `RenderError::Barcode`。

- [ ] **Step 1：写失败的测试**

```rust
#[test] fn qr_roundtrip() {
    // 模板：30×30mm 的 qrcode，value = "https://example.com/订单/42"
    // render_png(8 px/mm) → 用 rqrr 解码 → 内容与 value 相等
}
#[test] fn code128_has_bars_and_quiet_zone() {
    let m = encode(BarcodeFormat::Code128, "ABC-123").unwrap();
    assert_eq!(m.height, 1);
    assert!(m.data[..10].iter().all(|b| !b));            // 左静区
    assert!(m.data[m.width - 10..].iter().all(|b| !b));  // 右静区
    assert!(m.data[10]);                                  // 起始符第一条是深色
}
#[test] fn ean13_fills_check_digit() {
    assert_eq!(encode(BarcodeFormat::Ean13, "690123456789").unwrap().data,
               encode(BarcodeFormat::Ean13, "6901234567892").unwrap().data);
}
#[test] fn ean13_wrong_check_digit_is_error() {
    assert!(encode(BarcodeFormat::Ean13, "6901234567890").is_err());
}
#[test] fn code128_rejects_unencodable_value() { assert!(encode(BarcodeFormat::Code128, "中文").is_err()); }
```

- [ ] **Step 2：运行，确认失败。** `cargo test -p prt-render --test barcode`
- [ ] **Step 3：实现** `barcode.rs` 并接入 `draw.rs`。
- [ ] **Step 4：运行，确认通过。** `cargo test -p prt-render`
- [ ] **Step 5：提交。** `git commit -m "feat: 条码与二维码打印项"`

---

### Task 4：出纸后端（prt-print）

**Files:**
- Create: `crates/prt-print/Cargo.toml`、`crates/prt-print/src/{lib,runner,cups,unsupported}.rs`
- Test: `crates/prt-print/tests/cups.rs`

**Interfaces:**
- Produces:

```rust
pub struct Printer { pub name: String, pub is_default: bool }              // Serialize，camelCase
pub struct PrintOptions { pub printer: Option<String>, pub copies: u32, pub page_width_mm: f32, pub page_height_mm: f32 }
pub enum PrintError { Unsupported, NoPrinter, PrinterNotFound(String), Spooler(String), Io(String) }
pub trait PrintBackend: Send + Sync {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError>;
    /// 交给系统打印队列，返回队列里的任务号。返回成功只表示已入队，不表示纸已打出。
    fn print_pdf(&self, pdf: &[u8], opts: &PrintOptions) -> Result<String, PrintError>;
}
pub fn default_backend() -> Box<dyn PrintBackend>;   // unix → CupsBackend；其他 → UnsupportedBackend

// runner.rs
pub struct Output { pub status: i32, pub stdout: String, pub stderr: String }
pub trait CommandRunner: Send + Sync { fn run(&self, program: &str, args: &[String]) -> std::io::Result<Output>; }
pub struct SystemRunner;   // 真实执行，设置环境变量 LC_ALL=C，不经过 shell

// cups.rs
pub struct CupsBackend { /* runner */ }
impl CupsBackend { pub fn new(runner: Box<dyn CommandRunner>) -> Self }
```

CUPS 后端的行为：
- 列表：`lpstat -e`，每行一个打印机名。默认打印机：`lpstat -d`，输出 `system default destination: NAME` 时取 NAME，否则没有默认。
- `lpstat` 找不到（`io::ErrorKind::NotFound`）时，`list_printers` 返回空列表，不报错。
- `print_pdf`：
  1. `opts.printer` 为空时用默认打印机，没有默认则返回 `NoPrinter`。
  2. 打印机名必须在 `list_printers()` 的结果里，否则返回 `PrinterNotFound`，不调用 `lp`。
  3. `copies` 限制在 1 到 999。
  4. PDF 写入临时文件，调用 `lp -d NAME -n COPIES -o media=Custom.{w}x{h}mm -- FILE`，宽高保留一位小数。
  5. 从输出 `request id is NAME-123 (1 file(s))` 里取 `NAME-123`。退出码非 0 时返回 `Spooler(stderr)`。
  6. 临时文件在 `lp` 返回后删除（`lp` 会把文件拷进队列）。

- [ ] **Step 1：写失败的测试**，用一个记录调用并按程序名返回预设输出的 `FakeRunner`。

```rust
#[test] fn lists_printers_and_marks_default() {
    // lpstat -e → "HP_LaserJet\nPDF\n"；lpstat -d → "system default destination: PDF\n"
    // 结果：[{HP_LaserJet,false},{PDF,true}]
}
#[test] fn no_default_printer() { /* lpstat -d → "no system default destination\n" → 全部 is_default=false */ }
#[test] fn missing_lpstat_gives_empty_list() { /* runner 返回 NotFound → Ok(vec![]) */ }
#[test] fn print_invokes_lp_with_expected_args() {
    // printer=Some("PDF"), copies=2, 100×150mm
    // lp 的参数恰好是 ["-d","PDF","-n","2","-o","media=Custom.100.0x150.0mm","--",<临时文件路径>]
    // lp 被调用时该路径存在且内容等于传入的字节；返回后该路径已不存在
    // 返回值 == "PDF-12"（lp 输出 "request id is PDF-12 (1 file(s))\n"）
}
#[test] fn uses_default_printer_when_none_given() { /* -d 后面是 PDF */ }
#[test] fn no_printer_at_all() { /* 无默认且未指定 → Err(NoPrinter)，lp 未被调用 */ }
#[test] fn unknown_printer_never_reaches_lp() {
    for name in ["Nope", "-oraw", "PDF; rm -rf /"] { /* Err(PrinterNotFound(name))，lp 调用次数为 0 */ }
}
#[test] fn copies_are_clamped() { /* copies=0 → "-n","1"；copies=5000 → "-n","999" */ }
#[test] fn lp_failure_is_spooler_error() { /* 退出码 1，stderr "lp: Error - no such file" → Err(Spooler(包含该文字)) */ }
```

- [ ] **Step 2：运行，确认失败。** `cargo test -p prt-print`
- [ ] **Step 3：实现。**
- [ ] **Step 4：运行，确认通过。** `cargo test -p prt-print`
- [ ] **Step 5：提交。** `git commit -m "feat: 出纸后端接口与 CUPS 实现"`

---

### Task 5：本地服务的安全层（prt-server：探测、授权、令牌、跨域）

**Files:**
- Create: `crates/prt-server/Cargo.toml`、`crates/prt-server/src/{lib,security,allowlist,auth,routes}.rs`
- Test: `crates/prt-server/tests/security.rs`

**Interfaces:**
- Consumes: `prt_print::PrintBackend`
- Produces:

```rust
pub const PORTS: [u16; 3] = [17521, 17522, 17523];

#[async_trait] pub trait Authorizer: Send + Sync {
    /// 问用户是否信任这个来源。true 表示允许。
    async fn ask(&self, origin: &str) -> bool;
}
#[async_trait] pub trait HtmlRenderer: Send + Sync {
    async fn html_to_pdf(&self, html: &str, page: &prt_core::HtmlPage) -> Result<Vec<u8>, String>;
}
pub struct Allowlist { /* 路径 + 内存中的集合 */ }
impl Allowlist {
    pub fn load(path: PathBuf) -> Self;            // 文件不存在或损坏时当作空列表
    pub fn contains(&self, origin: &str) -> bool;
    pub fn insert(&self, origin: &str);            // 立即写盘
    pub fn remove(&self, origin: &str);            // 立即写盘
    pub fn list(&self) -> Vec<String>;             // 按字母序
}
pub struct ServerDeps {
    pub backend: Arc<dyn PrintBackend>, pub authorizer: Arc<dyn Authorizer>,
    pub html: Arc<dyn HtmlRenderer>, pub allowlist: Arc<Allowlist>,
}
pub fn router(deps: ServerDeps) -> axum::Router;
/// 依次尝试 ports，绑定到 127.0.0.1，返回实际端口。
pub async fn serve(deps: ServerDeps, ports: &[u16]) -> std::io::Result<(u16, tokio::task::JoinHandle<()>)>;
```

允许列表文件格式：`{"origins":["https://a.example"]}`。

本任务的接口：

| 方法与路径 | 鉴权 | 成功响应 |
|---|---|---|
| `GET /v1/ping` | 无 | `200 {"name":"prt4web","version":"<包版本>"}` |
| `POST /v1/auth/request` | 只要求合法的 Origin | `200 {"token":"<64 位十六进制>"}` |
| `GET /v1/printers` | 令牌 | `200 [{"name":"PDF","isDefault":true}]` |

规则：
- **Host 校验**（所有接口）：`Host` 必须是 `127.0.0.1:<端口>` 或 `localhost:<端口>`，否则 `403`。
- **Origin 校验**（除 ping 外）：必须有 `Origin`，形式是 `http://` 或 `https://` 开头；`null`、缺失或其他协议一律 `403`。
- **授权**：来源已在允许列表里则直接发令牌；否则调用 `Authorizer::ask`，允许则写入列表并发令牌，拒绝则 `403 {"error":"denied"}`，60 秒没有答复则 `408`。同一来源同时有多个请求时只调用一次 `ask`，共用结果。
- **令牌**：32 个随机字节的十六进制，只存内存，记录所属来源。请求带 `Authorization: Bearer <token>`。令牌不存在、所属来源与请求的 `Origin` 不同、或该来源已不在允许列表里，都返回 `401`。
- **跨域**：对 `/v1/ping` 和 `/v1/auth/request`，回显任意合法 Origin；对其他接口，只回显允许列表里的 Origin。预检（`OPTIONS`）按同样规则应答，并带 `Access-Control-Allow-Headers: authorization, content-type`、`Access-Control-Allow-Methods: GET, POST`、`Access-Control-Allow-Private-Network: true`、`Access-Control-Max-Age: 600`。
- 错误响应体统一为 `{"error":"<代码>","message":"<中文说明>"}`。

- [ ] **Step 1：写失败的测试**，用 `tower::ServiceExt::oneshot` 直接调 `router()`，配 `FakeAuthorizer`（可预设答案、可延迟、统计调用次数）和假的后端。

```rust
#[tokio::test] async fn ping_needs_no_origin()               { /* 200，name == "prt4web" */ }
#[tokio::test] async fn rejects_non_loopback_host()          { /* Host: evil.example:17521 → 403，ping 也一样 */ }
#[tokio::test] async fn rejects_missing_or_null_origin()     { /* 无 Origin、"null"、"file://" 请求 /v1/auth/request → 403，ask 调用 0 次 */ }
#[tokio::test] async fn approval_issues_token_and_persists() { /* ask→true：200，token 长 64；allowlist 文件里有该来源 */ }
#[tokio::test] async fn denial_is_403_and_not_persisted()    { /* ask→false：403；allowlist 为空 */ }
#[tokio::test] async fn known_origin_skips_prompt()          { /* 预置 allowlist：200，ask 调用 0 次 */ }
#[tokio::test] async fn concurrent_requests_prompt_once()    { /* ask 延迟 100ms；同来源并发 2 个请求：都 200，ask 调用 1 次 */ }
#[tokio::test] async fn printers_requires_token()            { /* 无令牌 401；正确令牌 200 且内容来自假后端 */ }
#[tokio::test] async fn token_is_bound_to_origin()           { /* A 的令牌配 Origin B → 401 */ }
#[tokio::test] async fn revoked_origin_invalidates_token()   { /* allowlist.remove 之后同一令牌 → 401 */ }
#[tokio::test] async fn preflight_allows_private_network()   { /* OPTIONS /v1/auth/request：204，带 Allow-Private-Network: true 且回显 Origin */ }
#[tokio::test] async fn cors_not_echoed_for_unknown_origin() { /* 未授权来源 GET /v1/printers：响应没有 Access-Control-Allow-Origin */ }
#[tokio::test] async fn corrupt_allowlist_file_is_empty()    { /* 文件内容 "not json" → load 不 panic，list() 为空 */ }
#[tokio::test] async fn serve_falls_back_to_next_port()      { /* 先占住一个端口，serve(&[占用的, 空闲的]) 返回空闲的 */ }
```

- [ ] **Step 2：运行，确认失败。** `cargo test -p prt-server`
- [ ] **Step 3：实现。** 授权去重用"来源 → 共享 future"的表，请求结束后清除。
- [ ] **Step 4：运行，确认通过。** `cargo test -p prt-server`
- [ ] **Step 5：提交。** `git commit -m "feat: 本地服务的来源授权与令牌校验"`

---

### Task 6：预览、打印任务与状态推送（prt-server）

**Files:**
- Create: `crates/prt-server/src/{jobs,ws}.rs`
- Modify: `crates/prt-server/src/{lib,routes}.rs`
- Test: `crates/prt-server/tests/jobs.rs`

**Interfaces:**
- Consumes: Task 1 的 `Content`、`validate`；Task 2 的 `render_pdf`；Task 4 的 `PrintBackend`；Task 5 的 `ServerDeps`、`HtmlRenderer`
- Produces（JSON 形状，SDK 依赖这些）：

```
POST /v1/preview      请求体 {"content": Content}                      → 200 application/pdf
POST /v1/jobs         请求体 {"content": Content, "options": Options}  → 202 Job
GET  /v1/jobs/{id}                                                    → 200 Job，不存在 404
GET  /v1/ws?token=<token>                                             → WebSocket

Options = {"printer"?: string, "copies"?: number /*默认 1*/}
Job     = {"id": "<uuid>", "status": "queued"|"rendering"|"printing"|"done"|"failed", "error"?: string}
WebSocket 下行消息 = {"type":"job","job": Job}
```

规则：
- 以上接口都要令牌（WebSocket 的令牌在查询参数里，同样校验 `Origin`）。
- 请求体上限 20MB，超过返回 `413`。
- JSON 解析失败返回 `400`；`validate` 失败返回 `422 {"error":"invalid","message":..., "path":"template.items[2].width"}`。
- 生成 PDF：模板走 `render_pdf`（放进 `spawn_blocking`），HTML 走 `HtmlRenderer::html_to_pdf`。
- 任务管线：`queued → rendering → printing → done`，任何一步出错进入 `failed` 并把原因写进 `error`。`done` 表示已交给系统打印队列。
- `PrintOptions` 的页面尺寸取 `Page::size_mm()`（HTML 任务取 `HtmlPage` 的尺寸，同样按方向交换）。
- 每次状态变化都向所有属于同一来源的 WebSocket 连接推送，一个来源看不到别的来源的任务；`GET /v1/jobs/{id}` 查别的来源的任务返回 `404`。
- 内存里只保留最近 200 个任务。

- [ ] **Step 1：写失败的测试。** 假后端可预设成功或失败并记录收到的 PDF；假 `HtmlRenderer` 返回固定字节 `b"%PDF-fake"`。

```rust
#[tokio::test] async fn preview_template_returns_pdf()        { /* 200，Content-Type application/pdf，以 %PDF 开头 */ }
#[tokio::test] async fn preview_html_uses_html_renderer()     { /* 响应体 == b"%PDF-fake" */ }
#[tokio::test] async fn preview_requires_token()              { /* 401 */ }
#[tokio::test] async fn invalid_template_is_422_with_path()   { /* 页面宽 0 → 422，path == "template.page.width" */ }
#[tokio::test] async fn malformed_json_is_400()               { }
#[tokio::test] async fn oversized_body_is_413()               { /* 21MB 的请求体 */ }
#[tokio::test] async fn job_reaches_done_and_backend_gets_pdf() {
    // POST /v1/jobs → 202，status == "queued"
    // 轮询 GET /v1/jobs/{id} 直到 done（最多 5 秒）
    // 假后端收到 1 次调用：字节以 %PDF 开头，copies == 2，printer == Some("PDF")，尺寸 100×150
}
#[tokio::test] async fn landscape_job_swaps_page_size()       { /* 后端收到 150×100 */ }
#[tokio::test] async fn backend_failure_marks_job_failed()    { /* 后端返回 PrinterNotFound("X") → status failed，error 含 "X" */ }
#[tokio::test] async fn html_render_failure_marks_job_failed(){ }
#[tokio::test] async fn unknown_job_is_404()                  { }
#[tokio::test] async fn other_origin_cannot_see_job()         { /* 来源 B 用自己的令牌查 A 的任务 → 404 */ }
#[tokio::test] async fn ws_pushes_status_changes_in_order()   {
    // 用 serve() 起真实端口，tokio-tungstenite 连接 /v1/ws?token=..（带 Origin 头）
    // 提交任务后依次收到 rendering、printing、done
}
#[tokio::test] async fn ws_rejects_bad_token()                { /* 握手得到 401 */ }
#[tokio::test] async fn old_jobs_are_evicted()                { /* 提交 201 个任务并等它们结束，第 1 个查不到 */ }
```

- [ ] **Step 2：运行，确认失败。** `cargo test -p prt-server --test jobs`
- [ ] **Step 3：实现。** 状态广播用 `tokio::sync::broadcast`，消息带来源，WebSocket 端按来源过滤。
- [ ] **Step 4：运行，确认通过。** `cargo test --workspace`
- [ ] **Step 5：提交。** `git commit -m "feat: 预览、打印任务与状态推送"`

---

### Task 7：JS SDK（packages/sdk）

**Files:**
- Create: `packages/sdk/package.json`、`tsconfig.json`、`tsup.config.ts`
- Create: `packages/sdk/src/{index,client,errors,types}.ts`
- Test: `packages/sdk/test/client.test.ts`

**Interfaces:**
- Consumes: Task 5、Task 6 的 HTTP 接口和 JSON 形状
- Produces（包名 `@prt4web/sdk`；IIFE 构建的全局变量名 `prt4web`）：

```ts
export interface ConnectOptions { host?: string /*默认 "127.0.0.1"*/; ports?: number[] /*默认 [17521,17522,17523]*/; timeoutMs?: number /*每个端口的探测超时，默认 800*/ }
export function connect(options?: ConnectOptions): Promise<Client>;

export class Client {
  readonly version: string;                 // Agent 版本
  getPrinters(): Promise<Printer[]>;
  preview(content: Content): Promise<Blob>; // application/pdf
  /** 任务到达 done 时 resolve；到达 failed 时以 PrintFailedError reject。 */
  print(content: Content, options?: PrintOptions): Promise<Job>;
  on(event: "job", listener: (job: Job) => void): () => void;   // 返回取消订阅的函数
  close(): void;
}
/** 把图片网址转成模板可用的 data URL（在浏览器里 fetch）。 */
export function toDataUrl(url: string): Promise<string>;

export class AgentNotFoundError extends Error { downloadUrl: string }   // 所有端口都探测不到
export class AuthorizationDeniedError extends Error {}                  // 用户拒绝，或超时未答复
export class InvalidContentError extends Error { path?: string }        // 服务端 422
export class PrintFailedError extends Error { job: Job }
export class AgentError extends Error { status: number; code: string }  // 其他非 2xx
```

- `types.ts` 里的 `Content`、`Template`、`Item`、`HtmlPage`、`PrintOptions`、`Printer`、`Job` 与 Task 1、Task 6 的 JSON 形状一一对应。
- `downloadUrl` 固定为 `https://github.com/if0rget/prt4web/releases`。

行为：
- `connect`：按顺序对每个端口 `GET /v1/ping`，第一个返回 `name === "prt4web"` 的就是 Agent；然后 `POST /v1/auth/request` 取令牌（这个请求不设超时，因为要等用户点弹窗）。
- 任一接口返回 `401` 时重新取一次令牌并重试一次，再失败才抛错。
- `print`：`POST /v1/jobs` 后通过 WebSocket 等结果。WebSocket 在第一次需要时建立，连不上时退化成每 500ms 轮询 `GET /v1/jobs/{id}`。
- 不依赖任何运行时库；`fetch` 和 `WebSocket` 用全局的。

- [ ] **Step 1：搭包。** `pnpm add -D typescript tsup vitest`，`tsup` 输出 `esm`、`cjs`、`iife` 三种格式和类型定义。脚本：`build`、`test`（`vitest run`）。

- [ ] **Step 2：写失败的测试**，用 `vi.stubGlobal` 替换 `fetch` 和 `WebSocket`。

```ts
it("探测到第二个端口上的 Agent")            // 17521 拒绝连接，17522 返回 ping → client.version 正确
it("忽略占用端口的其他程序")                // 17521 返回 200 但 name 不是 prt4web → 继续试下一个
it("所有端口都没有 Agent 时抛 AgentNotFoundError，并带 downloadUrl")
it("用户拒绝时抛 AuthorizationDeniedError")  // auth/request 返回 403；408 同样
it("请求带 Authorization 头")               // getPrinters 的请求头是 Bearer <token>
it("401 时重新授权并重试一次")              // 第一次 401，第二次 200 → 成功，auth/request 共调用 2 次
it("连续两次 401 时抛 AgentError")
it("preview 返回 PDF Blob")                 // blob.type === "application/pdf"
it("422 映射成 InvalidContentError 并带 path")
it("print 在收到 done 推送后 resolve")
it("print 在收到 failed 推送后以 PrintFailedError reject，error.job.error 有内容")
it("WebSocket 连不上时改用轮询")            // WebSocket 构造后立刻触发 error → 仍能 resolve
it("on('job') 的取消函数生效")
```

- [ ] **Step 3：运行，确认失败。** `pnpm --filter @prt4web/sdk test`
- [ ] **Step 4：实现。**
- [ ] **Step 5：运行，确认通过，并确认能构建。** `pnpm --filter @prt4web/sdk test && pnpm --filter @prt4web/sdk build`，预期 `dist/` 下有 `index.js`、`index.cjs`、`index.global.js`、`index.d.ts`。
- [ ] **Step 6：提交。** `git commit -m "feat: JS SDK"`

---

### Task 8：Tauri Agent 外壳（托盘、授权弹窗、设置页）

**Files:**
- Create: `apps/agent/`（用 `pnpm create tauri-app` 生成 Vue + TypeScript 模板后整理）
- Create: `apps/agent/src-tauri/src/{lib,main,authorizer,commands}.rs`
- Create: `apps/agent/src-tauri/src/html2pdf/{mod,unsupported}.rs`（本任务所有平台都先用占位实现）
- Create: `apps/agent/src/{App.vue,AuthorizeView.vue,SettingsView.vue}`
- Modify: 根 `Cargo.toml`（把 `apps/agent/src-tauri` 加进 members）
- Test: `apps/agent/src-tauri/src/authorizer.rs` 内的单元测试

**Interfaces:**
- Consumes: `prt_server::{serve, ServerDeps, Authorizer, HtmlRenderer, Allowlist, PORTS}`、`prt_print::default_backend`
- Produces:

```rust
// authorizer.rs —— 与窗口无关的部分，可单测
pub struct PendingAuthorizations { /* id → (origin, oneshot::Sender<bool>) */ }
impl PendingAuthorizations {
    pub fn create(&self, origin: &str) -> (String /*id*/, oneshot::Receiver<bool>);
    pub fn origin_of(&self, id: &str) -> Option<String>;
    pub fn resolve(&self, id: &str, allow: bool) -> bool;   // id 不存在返回 false
}
pub struct DialogAuthorizer { /* AppHandle + Arc<PendingAuthorizations> */ }   // impl Authorizer

// commands.rs —— Tauri 命令
fn authorization_origin(id: String) -> Option<String>;
fn resolve_authorization(id: String, allow: bool);
fn list_origins() -> Vec<String>;
fn revoke_origin(origin: String);
fn server_port() -> u16;

// html2pdf/mod.rs
pub struct WebviewHtmlRenderer { /* AppHandle */ }   // impl HtmlRenderer；本任务里返回 Err("当前平台暂不支持 HTML 打印")
```

行为与配置：
- 应用标识 `io.github.if0rget.prt4web`，产品名 `prt4web`。
- 启动时不创建任何窗口；关闭所有窗口不退出程序。
- 插件：`tauri-plugin-single-instance`（第二次启动时打开设置窗口）、`tauri-plugin-autostart`（默认开启，设置页可关）。
- 托盘菜单两项：`设置`、`退出`。左键点托盘图标也打开设置。
- 启动时调用 `serve(deps, &PORTS)`；三个端口都被占用时弹出错误对话框后退出。允许列表路径是 `app_config_dir()/allowed-origins.json`。
- 授权窗口：标签 `authorize-<id>`，420×260，置顶、居中、不可缩放，标题 `prt4web 授权`。内容：`以下网站请求使用本机打印机：`、来源（加粗）、按钮 `允许` 和 `拒绝`。直接关窗口等同拒绝。`DialogAuthorizer::ask` 等待结果，60 秒超时算拒绝并关闭窗口。
- 设置窗口：标签 `settings`，标题 `prt4web 设置`。显示服务端口、版本、开机自启开关、已授权来源列表（每行一个 `移除` 按钮）。
- Tauri 权限（capabilities）只授予标签匹配 `settings` 和 `authorize-*` 的窗口。
- 前端路由用 URL 的 hash：`#/authorize?id=<id>` 和 `#/settings`。

- [ ] **Step 1：生成工程并确认能启动。** 生成后 `pnpm --filter agent tauri dev`，预期出现默认窗口。然后删掉模板自带的示例代码和默认窗口配置。
- [ ] **Step 2：写失败的测试**（`authorizer.rs` 内）

```rust
#[tokio::test] async fn resolve_delivers_answer()        { /* create → resolve(id,true) → receiver 得到 true；origin_of 在 resolve 后为 None */ }
#[tokio::test] async fn resolve_unknown_id_is_false()    { }
#[tokio::test] async fn ids_are_unique_and_unguessable() { /* 两次 create 的 id 不同，长度 ≥ 32 */ }
#[tokio::test] async fn dropped_sender_reads_as_deny()   { /* 未 resolve 就移除条目 → receiver 出错，调用方按 false 处理 */ }
```

- [ ] **Step 3：运行，确认失败。** `cargo test -p prt4web-agent`（Step 1 整理工程时把 Rust 包名定为 `prt4web-agent`，`apps/agent/package.json` 的 `name` 定为 `agent`）
- [ ] **Step 4：实现** 上述全部行为。
- [ ] **Step 5：运行测试，确认通过。** `cargo test -p prt4web-agent`
- [ ] **Step 6：手动验证。** 启动 `pnpm --filter agent tauri dev`，另开终端执行：

```bash
curl -s http://127.0.0.1:17521/v1/ping
# 预期：{"name":"prt4web","version":"0.1.0"}
curl -s -X POST -H 'Origin: http://localhost:5500' http://127.0.0.1:17521/v1/auth/request
# 预期：弹出授权窗口显示 http://localhost:5500；点"允许"后 curl 输出 {"token":"..."}
# 再执行一次：不弹窗，直接返回令牌。设置页里能看到该来源，点"移除"后再请求会重新弹窗。
```

- [ ] **Step 7：提交。** `git commit -m "feat: Tauri Agent 外壳、授权弹窗与设置页"`

---

### Task 9：Linux 上的 HTML 转 PDF

这是规格里的第一项风险原型。如果 WebKitGTK 做不到"不弹对话框、可控纸张和边距地输出 PDF"，停下来报告，不要改用截图等替代办法。

**Files:**
- Create: `apps/agent/src-tauri/src/html2pdf/linux.rs`
- Modify: `apps/agent/src-tauri/src/html2pdf/mod.rs`、`apps/agent/src-tauri/src/lib.rs`
- Create: `docs/findings/html-to-pdf-linux.md`

**Interfaces:**
- Consumes: `prt_core::HtmlPage`、Task 8 的 `WebviewHtmlRenderer`
- Produces: `WebviewHtmlRenderer::html_to_pdf` 在 Linux 上的真实实现（其他平台仍是占位）。

实现方式：
1. 注册自定义协议 `prtdoc`：`prtdoc://localhost/<id>` 返回内存表里对应的 HTML（`Content-Type: text/html; charset=utf-8`），取走后不删除，渲染结束再删。
2. 每次渲染新建一个不可见窗口，标签 `render-<id>`，加载上面的地址。这个窗口**不在任何 capability 里**，页面里的脚本拿不到 Tauri 的接口。
3. 页面加载完成（`PageLoadEvent::Finished`）后，通过 `with_webview` 拿到 `webkit2gtk::WebView`，创建 `PrintOperation`：
   - `PageSetup`：自定义纸张（`HtmlPage` 的宽高，方向为 landscape 时交换），四边距都是 `margin_mm`。
   - `PrintSettings`：打印机 `Print to File`，输出格式 `pdf`，输出地址是临时目录里的文件。
   - 调用 `print()`（不是 `run_dialog()`），等 `finished` 或 `failed` 信号。
4. 读出 PDF 字节，关闭窗口，删除临时文件和内存表条目。
5. 整个过程超时 30 秒，超时返回错误并清理。同时进行的渲染不超过 2 个，其余排队。

- [ ] **Step 1：实现。**
- [ ] **Step 2：验证单页。** Agent 运行中，先按 Task 8 的方法取令牌存进 `$T`，然后：

```bash
curl -s -X POST http://127.0.0.1:17521/v1/preview \
  -H 'Origin: http://localhost:5500' -H "Authorization: Bearer $T" -H 'Content-Type: application/json' \
  -d '{"content":{"kind":"html","html":"<h1>你好 prt4web</h1><p>测试</p>","page":{"width":100,"height":150}}}' -o /tmp/out.pdf
cargo run -q -p pdfinfo -- /tmp/out.pdf
# 预期：pages=1 size_mm=100.0x150.0；过程中屏幕上不出现任何窗口或对话框
```

- [ ] **Step 3：验证分页与横向。** HTML 换成 200 个 `<p>` 段落，预期 `pages` 大于 1；加 `"orientation":"landscape"`，预期 `size_mm=150.0x100.0`。
- [ ] **Step 4：验证隔离。** HTML 换成 `<script>document.title = String(typeof window.__TAURI__ + typeof window.__TAURI_INTERNALS__)</script>` 并在实现里临时打印窗口标题，预期是 `undefinedundefined`。确认后去掉临时打印。
- [ ] **Step 5：验证超时。** HTML 换成 `<script>while(true){}</script>`，预期 30 秒左右返回 5xx 错误，之后再发正常请求仍然成功。
- [ ] **Step 6：写结论** `docs/findings/html-to-pdf-linux.md`：能否控制纸张、边距、分页；不可见窗口是否能正常出 PDF；遇到的问题和绕过办法；WebKitGTK 版本。
- [ ] **Step 7：提交。** `git commit -m "feat: Linux 上的 HTML 转 PDF"`

---

### Task 10：示例页、浏览器连通性与端到端验证

**Files:**
- Create: `examples/basic/index.html`、`examples/basic/README.md`
- Create: `docs/findings/browser-connectivity.md`
- Modify: `package.json`（脚本 `example`）、`README.md`（加"本地开发"一节）

**Interfaces:**
- Consumes: `packages/sdk/dist/index.global.js`（全局 `prt4web`）

示例页（单个 HTML 文件，不用构建工具，直接引 SDK 的 IIFE 产物）包含：
- 连接状态和 Agent 版本；没装 Agent 时显示下载链接
- 打印机下拉框
- 一个模板任务：含中文文本、一张内嵌 data URL 图片、一个二维码、一个 Code128、外框矩形；100×150mm
- 一个 HTML 任务：一段带表格的 HTML
- 每个任务有 `预览`（在 `<iframe>` 里显示 PDF）和 `打印` 按钮，下方显示任务状态变化

根脚本 `pnpm example`：先构建 SDK，再用一个静态文件服务器在 `http://localhost:5500` 提供仓库根目录。

- [ ] **Step 1：写示例页和脚本。**
- [ ] **Step 2：浏览器里走一遍。** 启动 Agent 和 `pnpm example`，打开 `http://localhost:5500/examples/basic/`。预期：弹出授权窗口 → 允许后列出打印机 → 两个任务的预览都能显示 PDF，中文、图片、二维码都在。
- [ ] **Step 3：真实出纸验证（需要用户先装 CUPS）。** 本机目前没有 CUPS，请用户执行 `sudo apt install cups printer-driver-cups-pdf`。之后示例页的打印机列表应出现 `PDF`；点 `打印`，状态依次显示 `rendering → printing → done`，`~/PDF/` 下出现文件，用 `cargo run -q -p pdfinfo` 检查页面尺寸是 `100.0x150.0`。用户拒绝安装或环境不支持时，在报告里写明这一步未验证，不要标记为通过。
- [ ] **Step 4：记录浏览器连通性** `docs/findings/browser-connectivity.md`。本机能测的只有 `http://localhost` 页面访问 `127.0.0.1` 这一种情况，如实记录。文档里列出还需要用户在真实环境补测的矩阵（Chrome、Edge、Firefox、Safari × HTTPS 公网页面 × HTTP 与 WebSocket），每格留空待填，并写明测试步骤。
- [ ] **Step 5：README 加"本地开发"一节**：系统依赖、`pnpm install`、启动 Agent、运行示例、跑测试的命令。
- [ ] **Step 6：提交。** `git commit -m "feat: 示例页与端到端验证记录"`

---

### Task 11：三平台 CI

**Files:**
- Create: `.github/workflows/ci.yml`

行为：
- 触发：推送到 `main` 和所有 PR。
- 矩阵：`ubuntu-latest`、`windows-latest`、`macos-latest`。Rust 用 stable，不指定版本号。
- Ubuntu 上先装 Tauri 的系统依赖（`libwebkit2gtk-4.1-dev`、`libayatana-appindicator3-dev`、`librsvg2-dev` 等）和 `fonts-noto-cjk`。
- 步骤：`pnpm install --frozen-lockfile` → `pnpm --filter @prt4web/sdk test` → `pnpm --filter @prt4web/sdk build` → `cargo test --workspace` → `pnpm --filter agent tauri build`。
- 把各平台的安装包作为构建产物上传。
- 缓存 cargo 和 pnpm。

- [ ] **Step 1：写工作流并推送。**
- [ ] **Step 2：确认结果。** 三个平台的任务都通过。Windows、macOS 上 `prt-print` 的 CUPS 测试按 `#[cfg(unix)]` 处理（macOS 运行，Windows 跳过）。如果某个平台因为平台相关代码编译失败，修到通过为止；如果是 Skia 预编译包在该平台缺失，停下来报告。
- [ ] **Step 3：提交。** `git commit -m "chore: 三平台 CI"`

---

### Task 12：导入证书，提供 HTTPS 和 WSS

用途：HTTPS 页面访问 `http://127.0.0.1` 在部分浏览器上会被当作混合内容拦截。用户导入一张自己域名的证书（该域名解析到 `127.0.0.1`），页面就能通过 `https://<域名>:<端口>` 访问 Agent。

**Files:**
- Create: `crates/prt-server/src/tls.rs`
- Modify: `crates/prt-server/src/{lib,security}.rs`
- Modify: `apps/agent/src-tauri/src/{lib,commands}.rs`、`apps/agent/src/SettingsView.vue`
- Modify: `packages/sdk/src/{index,client,types}.ts`
- Create: `docs/https.md`
- Test: `crates/prt-server/tests/tls.rs`、`packages/sdk/test/secure.test.ts`

**Interfaces:**
- Consumes: Task 5 的 `ServerDeps`、`router`、Host 校验；Task 7 的 `connect`、`Client`；Task 8 的设置页和命令
- Produces:

```rust
// prt-server
pub const TLS_PORTS: [u16; 3] = [17531, 17532, 17533];
pub struct TlsIdentity { pub cert_pem: Vec<u8>, pub key_pem: Vec<u8> }
pub struct CertInfo { pub dns_names: Vec<String>, pub not_after: String /*RFC 3339*/, pub expired: bool }   // Serialize，camelCase
pub enum TlsError { InvalidCertificate(String), InvalidKey(String), KeyMismatch, Expired, NoDnsName }
/// 解析并检查：证书链能解析、私钥能解析、私钥与证书匹配、证书里至少有一个 DNS 名称。过期不算错误，只在 CertInfo 里标出。
pub fn inspect_identity(id: &TlsIdentity) -> Result<CertInfo, TlsError>;
pub struct TlsHandle { /* 端口 + 关闭信号 */ }
impl TlsHandle { pub fn port(&self) -> u16; pub async fn shutdown(self); }
/// 在 127.0.0.1 上依次尝试 ports，提供与 HTTP 相同的全部接口（含 WebSocket）。
pub async fn serve_tls(deps: ServerDeps, id: TlsIdentity, ports: &[u16]) -> Result<TlsHandle, TlsError 或 io::Error 的合并类型>;

// agent 命令
fn import_certificate(cert_path: String, key_path: String) -> Result<CertInfo, String>;
fn certificate_info() -> Option<CertInfo>;
fn remove_certificate();
fn tls_port() -> Option<u16>;
```

```ts
// SDK：ConnectOptions 增加
secureHost?: string;      // 证书上的域名，例如 "print.example.com"
securePorts?: number[];   // 默认 [17531, 17532, 17533]
```

规则：
- 只支持 PEM：一个证书文件（可含证书链）加一个私钥文件。
- `ServerDeps` 需要能 `Clone`（成员都是 `Arc`），HTTP 和 HTTPS 两个监听共用同一份状态，令牌和任务互通。
- **Host 校验**：HTTPS 监听接受回环地址，以及证书 DNS 名称里的主机名（支持 `*.example.com` 通配一级）；HTTP 监听的规则不变，仍然只接受回环地址。
- 导入时：`inspect_identity` 失败则拒绝并给出中文原因；证书已过期也拒绝。通过后把两个文件复制到 `app_config_dir()/tls/cert.pem` 和 `key.pem`，unix 上权限设为 `0600`，然后启动（或重启）HTTPS 监听，不需要重启程序。
- 启动时：`tls/` 下有证书就启动 HTTPS 监听；证书损坏或三个端口都被占用时只记录日志，HTTP 照常工作。证书在运行期间过期不停止监听，只在设置页提示。
- 移除证书：停止 HTTPS 监听并删除两个文件。
- 私钥不通过任何接口或命令返回，不写进日志。
- 设置页增加"HTTPS 证书"一节：未导入时显示说明和 `导入证书` 按钮（用 `tauri-plugin-dialog` 依次选证书文件和私钥文件）；已导入时显示域名、到期时间、HTTPS 端口和 `移除` 按钮；已过期时用红字标出 `证书已过期`。
- SDK：设置了 `secureHost` 时，先按 `securePorts` 探测 `https://<secureHost>:<端口>/v1/ping`，都不通再退回 HTTP；连上 HTTPS 后 WebSocket 用 `wss://`。没设置 `secureHost` 时行为与之前完全一样。
- `docs/https.md`：说明什么时候需要证书、怎么准备（自己的域名加一条指向 `127.0.0.1` 的 A 记录，用 DNS 验证方式签发证书）、怎么导入、SDK 怎么配置。

- [ ] **Step 1：写失败的测试** `crates/prt-server/tests/tls.rs`，用 `rcgen`（dev 依赖）现场生成证书；客户端用 `reqwest`，把生成的证书加为信任根，并把 `print.test` 解析到 `127.0.0.1`。

```rust
#[test] fn inspect_reports_names_and_expiry()        { /* 证书 SAN = print.test → dns_names == ["print.test"]，expired == false */ }
#[test] fn inspect_flags_expired_certificate()       { /* not_after 在过去 → Ok，expired == true */ }
#[test] fn inspect_rejects_garbage()                 { /* cert_pem = b"hello" → Err(InvalidCertificate)；key 同理 → Err(InvalidKey) */ }
#[test] fn inspect_rejects_mismatched_key()          { /* A 的证书配 B 的私钥 → Err(KeyMismatch) */ }
#[test] fn inspect_rejects_certificate_without_dns_name() { /* 只有 IP SAN → Err(NoDnsName) */ }
#[tokio::test] async fn https_ping_works_with_cert_hostname() { /* GET https://print.test:<端口>/v1/ping → 200 */ }
#[tokio::test] async fn https_accepts_loopback_host_too()     { /* Host: 127.0.0.1:<端口> → 不是 403（客户端跳过证书名校验） */ }
#[tokio::test] async fn https_rejects_other_hostnames()       { /* Host: evil.example → 403 */ }
#[tokio::test] async fn wildcard_certificate_matches_one_level() { /* SAN *.print.test：a.print.test 通过；a.b.print.test 和 print.test → 403 */ }
#[tokio::test] async fn http_listener_still_rejects_cert_hostname() { /* 普通 HTTP 端口上 Host: print.test → 403 */ }
#[tokio::test] async fn token_from_http_works_on_https()      { /* 两个监听共用状态 */ }
#[tokio::test] async fn shutdown_frees_the_port()             { /* shutdown 之后同一端口可以再次绑定 */ }
```

`packages/sdk/test/secure.test.ts`：

```ts
it("设置 secureHost 时优先连 HTTPS")            // 第一个请求是 https://print.example.com:17531/v1/ping
it("HTTPS 都不通时退回 HTTP")
it("连上 HTTPS 后 WebSocket 用 wss")           // 构造参数以 wss://print.example.com:17531/v1/ws 开头
it("没设置 secureHost 时不发任何 https 请求")
```

- [ ] **Step 2：运行，确认失败。** `cargo test -p prt-server --test tls`、`pnpm --filter @prt4web/sdk test`
- [ ] **Step 3：实现** 服务端、Agent 命令与设置页、SDK、文档。
- [ ] **Step 4：运行，确认通过。** `cargo test --workspace && pnpm --filter @prt4web/sdk test`
- [ ] **Step 5：手动验证。** 用 `openssl` 生成一张 SAN 为 `print.test` 的自签证书，在设置页导入。预期设置页显示域名 `print.test` 和到期时间；然后：

```bash
curl -s --cacert cert.pem --resolve print.test:17531:127.0.0.1 https://print.test:17531/v1/ping
# 预期：{"name":"prt4web","version":"0.1.0"}
ls -l ~/.config/io.github.if0rget.prt4web/tls/
# 预期：cert.pem 和 key.pem 的权限都是 -rw-------
```

点 `移除` 后同一条 curl 连接失败，`tls/` 目录下两个文件已删除。再导入一张证书和不匹配的私钥，预期被拒绝并提示原因。

- [ ] **Step 6：提交。** `git commit -m "feat: 导入证书，提供 HTTPS 和 WSS"`

---

## 本计划完成后的状态

对照 `docs/milestones.md` 的 M1 验收标准：

| 验收项 | 本计划结束时 |
|---|---|
| 三平台各用真实打印机静默打印 | Linux：CI 里用 cups-pdf 虚拟打印机验证了后端链路（模板渲染成 PDF → `lp` → cups-pdf 输出文件，检查页数和纸张尺寸），HTML 在 `zh_CN.UTF-8` 下经 Agent 渲染成 PDF；示例页 → SDK → Agent → cups-pdf 的完整走查没有做；真实打印机、Windows、macOS 未验证 |
| 预览与出纸位置偏差不超过 1mm | 预览与打印走同一条渲染流程、用同样的内容生成 PDF；渲染位置有像素级测试；纸面实测未做 |
| 未授权来源被拒绝 | 有自动化测试覆盖 |
| 风险原型结论写入 docs | Linux HTML 转 PDF 有结论；浏览器连通性只有本机部分；Windows 出纸在 M1-b |
