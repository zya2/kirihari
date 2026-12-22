fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/kirihari.ico");
        if let Err(e) = res.compile() {
            println!("cargo:warning=icon resource failed: {e}");
        }
    }
    println!("cargo:rerun-if-changed=../../assets/kirihari.ico");
}
