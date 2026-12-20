fn main() {
    // 嵌入品牌图标（RT_GROUP_ICON 资源 ID 1），IExplorerCommand::GetIcon
    // 以 "<本 DLL 路径>,-1" 引用。按目标平台判断而非宿主，
    // 交叉编译 Windows 目标时同样嵌入。
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=../../installer/mzip.ico");
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("../../installer/mzip.ico");
        resource
            .compile()
            .expect("failed to embed the Windows explorer icon");
    }
}
