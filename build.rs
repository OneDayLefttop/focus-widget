//! Embeds the application icon into the Windows executable as resource ID 1,
//! which GPUI loads as the window class icon (taskbar/title bar).

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(target_os = "windows")]
    {
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
        let icon = std::path::Path::new(&manifest_dir).join("assets").join("icon.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(&icon.to_string_lossy());
        res.compile().expect("failed to embed the application icon");
    }
}
