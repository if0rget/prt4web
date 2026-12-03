fn main() {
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
