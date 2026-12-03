//! Build script: Windows icon + application manifest.

fn main() {
    // ── Windows icon / manifest resources ────────────────────────────────
    println!("cargo:rerun-if-changed=assets/logo.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");

    #[cfg(target_os = "windows")]
    {
        let assets = std::path::Path::new("assets");
        let mut res = winres::WindowsResource::new();

        // gpui-fast 的 `windows-manifest-provided-by-host` 约定由宿主程序嵌入清单。
        // 清单声明 Common-Controls 6，否则 comctl32 只加载 v5，
        // `TaskDialogIndirect`（gpui-fast 原生对话框）在加载期就会找不到入口点。
        let manifest = assets.join("app.manifest");
        #[allow(clippy::expect_used)]
        let manifest_str = manifest.to_str().expect("manifest path is valid utf-8");
        res.set_manifest_file(manifest_str);

        let ico = assets.join("logo.ico");
        if ico.exists() {
            // 局部 `#[allow]` 而非 crate-level 抑制，避免误伤业务代码。
            #[allow(clippy::expect_used)]
            let icon_str = ico.to_str().expect("ico path is valid utf-8");
            res.set_icon(icon_str);
        } else {
            println!("cargo:warning=assets/logo.ico not found, skip exe icon embed");
        }

        if let Err(e) = res.compile() {
            println!("cargo:warning=embed resources failed: {e}");
        }
    }
}
