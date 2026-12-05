/// Windows 目标：把 PDFium 复制到可执行文件旁边（`pdfium.dll` 只从 exe 所在目录加载），
/// 让 `cargo run`、`cargo test`、`tauri dev` 开箱即用。文件不存在时只警告，不让构建失败；
/// 打包时由 `scripts/check-pdfium.mjs`（beforeBundleCommand）把关。
fn copy_pdfium() {
    // 构建脚本运行在宿主上，要看目标平台而不是 cfg!(windows)。
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    use std::path::PathBuf;
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let src = manifest.join("../../../vendor/pdfium/win-x64/pdfium.dll");
    println!("cargo:rerun-if-changed={}", src.display());
    if !src.is_file() {
        println!("cargo:warning=找不到 vendor/pdfium/win-x64/pdfium.dll，Windows 上将无法打印：先运行 pnpm fetch:pdfium");
        // tauri-build 会因为资源文件不存在而让构建失败；这里只对本次编译去掉资源清单，
        // 让 cargo build / cargo test / tauri dev 只警告。打包时 beforeBundleCommand 仍会拦下。
        // TAURI_CONFIG 可能已带有 Tauri CLI 传来的 --config 覆盖（JSON 合并补丁），在其上叠加而不是覆盖。
        match without_resources(std::env::var("TAURI_CONFIG").ok().as_deref()) {
            Ok(patch) => std::env::set_var("TAURI_CONFIG", patch),
            Err(e) => println!("cargo:warning=TAURI_CONFIG 不是合法的 JSON 对象（{e}），保持原样；构建可能因缺少 pdfium.dll 而失败"),
        }
        return;
    }
    // OUT_DIR = target/<profile>/build/<包>-<哈希>/out；可执行文件在 target/<profile>/，测试在其下的 deps/。
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let Some(profile_dir) = out.ancestors().nth(3) else {
        println!("cargo:warning=无法确定输出目录，没有复制 pdfium.dll");
        return;
    };
    for dir in [profile_dir.to_path_buf(), profile_dir.join("deps")] {
        if dir.is_dir() {
            if let Err(e) = std::fs::copy(&src, dir.join("pdfium.dll")) {
                println!("cargo:warning=复制 pdfium.dll 到 {} 失败：{e}", dir.display());
            }
        }
    }
}

#[path = "build_config.rs"]
mod build_config;
use build_config::without_resources;

fn main() {
    println!("cargo:rerun-if-changed=build_config.rs");
    copy_pdfium();
    // 声明应用自己的命令，生成 allow-<命令> 权限；未在 capabilities 里授予的窗口无法调用。
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "authorization_origin",
            "resolve_authorization",
            "server_port",
            "list_origins",
            "revoke_origin",
            "autostart_enabled",
            "set_autostart",
            "import_certificate",
            "certificate_info",
            "remove_certificate",
            "tls_port",
        ]),
    ))
    .expect("tauri 构建配置有误");
}
