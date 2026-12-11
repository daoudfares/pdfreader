fn main() {
    // Gives the Windows executable its icon in the file explorer.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/icon.ico")
            .compile()
            .expect("the icon resource compiles");
    }
}
