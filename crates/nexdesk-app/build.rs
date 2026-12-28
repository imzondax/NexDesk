// NexDesk, KG Tech
fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=lang");
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/main.slint", config)?;
    // The icon and the version that Windows and the installer show.
    println!("cargo:rerun-if-changed=../../assets/nexdesk.ico");
    winresource::WindowsResource::new()
        .set_icon("../../assets/nexdesk.ico")
        .set("ProductName", "NexDesk")
        .set("FileDescription", "NexDesk")
        .set("CompanyName", "KG Tech")
        .set("LegalCopyright", "© 2026 KG Tech")
        .compile()?;
    Ok(())
}
