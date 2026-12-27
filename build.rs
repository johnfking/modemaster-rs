//! Give the program its icon in Explorer and on the taskbar.
fn main() {
    println!("cargo:rerun-if-changed=assets/logo.ico");
    #[cfg(windows)]
    if let Err(e) = winresource::WindowsResource::new().set_icon("assets/logo.ico").compile() {
        println!("cargo:warning=no program icon: {e}");
    }
}
