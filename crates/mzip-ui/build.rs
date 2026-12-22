fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=../../installer/mzip.ico");
        let mut resource = winresource::WindowsResource::new();
        resource
            .set("FileDescription", "mzip")
            .set("ProductName", "mzip")
            .set("CompanyName", "mzip project");
        resource.set_icon("../../installer/mzip.ico");
        resource
            .compile()
            .expect("failed to embed the Windows application icon");
    }
}
