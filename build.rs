fn main() {
    println!("cargo:rerun-if-changed=assets/icon.png");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    // 编译 Slint 界面，并嵌入图片资源
    slint_build::compile_with_config(
        "ui/settings.slint",
        slint_build::CompilerConfiguration::new()
            .with_edition((1, 19))
            .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles),
    )
    .unwrap();

    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    println!("cargo:rustc-env=BUILD_TIMESTAMP={timestamp}");

    // Windows 可执行文件图标
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/icon.ico")
            .compile()
            .unwrap();
    }
}
