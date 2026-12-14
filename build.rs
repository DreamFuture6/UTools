fn main() {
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

    // Release 构建时复制 OCR 模型
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo:rerun-if-changed=assets/ocr");

        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        let release = out.ancestors().find(|p| p.ends_with("release")).unwrap();

        copy_dir(
            std::path::Path::new("assets/ocr"),
            &release.join("assets/ocr"),
        )
        .unwrap();
    }
}

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;

    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());

        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            if !target.exists() || entry.metadata()?.modified()? > target.metadata()?.modified()? {
                std::fs::copy(entry.path(), target)?;
            }
        }
    }
    Ok(())
}
