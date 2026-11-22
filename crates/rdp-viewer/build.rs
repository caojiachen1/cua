fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/icon.ico");
    resource.set("ProductName", "Cua 观察窗");
    resource.set("FileDescription", "Cua 观察窗");
    resource.set("CompanyName", "CUA");
    resource.set("OriginalFilename", "cua-rdp-viewer.exe");
    if let Err(error) = resource.compile() {
        println!("cargo:warning=failed to embed icon: {error}");
    }
}
