fn main() {
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=../../assets/icons/icon.ico");
        let is_debug = std::env::var("PROFILE").as_deref() == Ok("debug");
        let display_name = if is_debug { "Queryn (DEV)" } else { "Queryn" };

        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icons/icon.ico");
        res.set("ProductName", display_name);
        res.set("FileDescription", display_name);
        res.set("InternalName", display_name);
        res.set("OriginalFilename", "queryn.exe");
        if let Err(err) = res.compile() {
            println!("cargo:warning=Failed to embed Windows app icon: {err}");
        }
    }
}
