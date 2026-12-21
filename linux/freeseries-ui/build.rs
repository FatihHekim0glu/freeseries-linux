fn main() {
    // Fonts are the system's (fontconfig), so nothing is pre-rendered; the style is only used by std-widgets,
    // which this crate does not import: every widget is in ui/theme.slint.
    let mut cfg = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedForSoftwareRenderer);
    let mut root = std::path::PathBuf::from("ui/app.slint");
    println!("cargo:rerun-if-changed=ui");
    // Interaction tests (feature `uitest`, tests/common): the tests find elements by accessible label and by id.
    // The software-renderer embedding makes the compiler drop every accessible-* property, so this build embeds the
    // files instead (same pixels at run time) and keeps debug info for ids. That compiler also insists that
    // `accessible-role` is constant, which the dist build never checks: the sources are copied to OUT_DIR with the
    // non-constant ones made constant (a role only matters to the tests as a label carrier).
    if std::env::var_os("CARGO_FEATURE_UITEST").is_some() {
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("ui");
        copy_patched(std::path::Path::new("ui"), &out);
        root = out.join("app.slint");
        cfg = cfg.with_debug_info(true).embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    }
    slint_build::compile_with_config(root, cfg).unwrap();
}

fn copy_patched(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let (p, t) = (e.path(), to.join(e.file_name()));
        if p.is_dir() {
            copy_patched(&p, &t);
        } else if p.extension().is_some_and(|x| x == "slint") {
            let s = std::fs::read_to_string(&p).unwrap();
            // `accessible-role: <cond> ? button : none;` -> `accessible-role: button;`
            let s = s.lines().map(|l| match (l.find("accessible-role:"), l.find('?')) {
                (Some(i), Some(_)) if l[i..].contains(" : none;") || l[i..].contains(": none;") => format!("{}accessible-role: button;", &l[..i]),
                _ => l.to_string(),
            }).collect::<Vec<_>>().join("\n");
            if std::fs::read(&t).ok().as_deref() != Some(s.as_bytes()) { std::fs::write(&t, s).unwrap(); }
        } else {
            if std::fs::read(&t).ok() != std::fs::read(&p).ok() { std::fs::copy(&p, &t).unwrap(); }
        }
    }
}
