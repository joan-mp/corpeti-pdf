//! Puts the icon into the program for Windows. Does nothing elsewhere.

fn main() {
    println!("cargo:rerun-if-changed=data/corpeti-pdf.ico");
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    if let Err(e) = winresource::WindowsResource::new().set_icon("data/corpeti-pdf.ico").compile() {
        println!("cargo:warning=no icon: {e}");
    }
}
