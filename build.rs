fn main() {
    println!("cargo:rerun-if-changed=jsrec.rc");
    println!("cargo:rerun-if-changed=assets/jsrec.ico");
    println!("cargo:rerun-if-changed=assets/jsrec.manifest");
    // 嵌入图标与清单（高 DPI / 视觉样式）。找不到资源编译器时只警告，不阻断构建。
    if let Err(e) = embed_resource::compile("jsrec.rc", embed_resource::NONE).manifest_optional() {
        println!("cargo:warning=嵌入图标/清单失败（需要 Windows SDK 的 rc.exe）：{e}");
    }
}
