fn main() {
    #[cfg(windows)]
    {
        let ico = std::path::Path::new("../../assets/deskflow-rs.ico");
        if ico.exists() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon(ico.to_str().unwrap());
            res.set("ProductName", "Deskflow RS");
            res.set("FileDescription", "Deskflow RS — Dual-PC Control");
            let _ = res.compile();
        }
    }
}
