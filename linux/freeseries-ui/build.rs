fn main() {
    // Fonts are the system's (fontconfig), so nothing is pre-rendered; the style is only used by std-widgets,
    // which this crate does not import: every widget is in ui/theme.slint.
    let cfg = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedForSoftwareRenderer);
    slint_build::compile_with_config("ui/app.slint", cfg).unwrap();
}
