//! WP10 acceptance: the icon fixtures return data URLs. Pure file-system tests: every case builds its own
//! XDG tree under `CARGO_TARGET_TMPDIR` and hands the directories to `icons::lookup_in`, so no
//! environment variable is touched and nothing depends on this machine's icon themes.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::PathBuf;

use freeseriesd::icons::{Dirs, base64, lookup_in};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-bytes";
const SVG: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg'/>";

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Tree {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("icons-fixture")
            .join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Tree(root)
    }
    fn file(&self, rel: &str, bytes: &[u8]) -> &Tree {
        let p = self.0.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
        self
    }
    fn desktop(&self, rel: &str, body: &str) -> &Tree {
        self.file(
            &format!("share/applications/{rel}"),
            format!("[Desktop Entry]\nType=Application\n{body}\n").as_bytes(),
        )
    }
    fn dirs(&self) -> Dirs {
        let share = self.0.join("share");
        Dirs {
            data: vec![share.clone()],
            icons: vec![],
            pixmaps: vec![share.join("pixmaps")],
            theme: None,
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn png_url(bytes: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64(bytes))
}

fn svg_url(bytes: &[u8]) -> String {
    format!("data:image/svg+xml;base64,{}", base64(bytes))
}

#[test]
fn a_desktop_file_found_by_app_id_gives_its_hicolor_png() {
    let t = Tree::new("by-id");
    t.desktop("org.mozilla.firefox.desktop", "Name=Firefox\nIcon=firefox")
        .file("share/icons/hicolor/32x32/apps/firefox.png", PNG);
    let url = lookup_in(&t.dirs(), "org.mozilla.firefox").expect("icon");
    assert_eq!(url, png_url(PNG));
    assert!(url.starts_with("data:image/png;base64,"));
}

#[test]
fn thirty_two_beats_forty_eight_beats_scalable_and_svg_is_served_as_svg() {
    let t = Tree::new("sizes");
    t.desktop("a.desktop", "Icon=a")
        .file("share/icons/hicolor/scalable/apps/a.svg", SVG)
        .file("share/icons/hicolor/48x48/apps/a.png", b"png48")
        .file("share/icons/hicolor/32x32/apps/a.png", b"png32");
    assert_eq!(lookup_in(&t.dirs(), "a").unwrap(), png_url(b"png32"));
    fs::remove_file(t.0.join("share/icons/hicolor/32x32/apps/a.png")).unwrap();
    assert_eq!(lookup_in(&t.dirs(), "a").unwrap(), png_url(b"png48"));
    fs::remove_file(t.0.join("share/icons/hicolor/48x48/apps/a.png")).unwrap();
    assert_eq!(lookup_in(&t.dirs(), "a").unwrap(), svg_url(SVG));
}

#[test]
fn startup_wm_class_and_exec_basename_find_apps_whose_file_name_differs() {
    let t = Tree::new("wmclass");
    t.desktop(
        "discord-stable.desktop",
        "Exec=/opt/discord/Discord %U\nStartupWMClass=discord\nIcon=discord-icon",
    )
    .desktop(
        "kde/foo.desktop",
        "Exec=env X=1 /usr/bin/mpv --player %f\nIcon=mpv-icon",
    )
    .file(
        "share/icons/hicolor/48x48/apps/discord-icon.png",
        b"discord",
    )
    .file("share/icons/hicolor/48x48/apps/mpv-icon.png", b"mpv");
    assert_eq!(
        lookup_in(&t.dirs(), "Discord").unwrap(),
        png_url(b"discord"),
        "WM class, case-insensitive"
    );
    assert_eq!(
        lookup_in(&t.dirs(), "mpv").unwrap(),
        png_url(b"mpv"),
        "exec basename, in a subdirectory"
    );
}

#[test]
fn the_kde_theme_and_what_it_inherits_come_before_hicolor_and_use_breezes_layout() {
    let t = Tree::new("kde-theme");
    t.desktop("app.desktop", "Icon=app")
        .file(
            "share/icons/MyTheme/index.theme",
            b"[Icon Theme]\nName=MyTheme\nInherits=breeze,Adwaita\n",
        )
        .file("share/icons/breeze/apps/48/app.svg", SVG)
        .file("share/icons/hicolor/32x32/apps/app.png", PNG);
    let mut dirs = t.dirs();
    dirs.theme = Some("MyTheme".into());
    assert_eq!(
        lookup_in(&dirs, "app").unwrap(),
        svg_url(SVG),
        "breeze (inherited) wins over hicolor"
    );
    dirs.theme = None;
    assert_eq!(lookup_in(&dirs, "app").unwrap(), png_url(PNG));
}

#[test]
fn kdeglobals_names_the_theme() {
    let t = Tree::new("kdeglobals");
    t.file(
        "home/.config/kdeglobals",
        b"[General]\nx=1\n[Icons]\nTheme=breeze-dark\n",
    );
    let home = t.0.join("home");
    let dirs = Dirs::with(&|k| match k {
        "HOME" => Some(home.to_string_lossy().into_owned()),
        "XDG_DATA_DIRS" => Some("/nonexistent".into()),
        _ => None,
    });
    assert_eq!(dirs.theme.as_deref(), Some("breeze-dark"));
    assert!(
        dirs.data.contains(&home.join(".local/share"))
            && dirs.data.contains(&PathBuf::from("/nonexistent"))
    );
}

#[test]
fn the_theme_comes_from_the_kconfig_cascade_else_breeze() {
    let t = Tree::new("kdedefaults");
    t.file("home/.config/kdeglobals", b"[General]\nx=1\n");
    t.file(
        "home/.config/kdedefaults/kdeglobals",
        b"[Icons]\nTheme=breeze-dark\n",
    );
    t.file("etc/xdg/kdeglobals", b"[Icons]\nTheme=from-etc\n");
    let (home, etc) = (t.0.join("home"), t.0.join("etc/xdg"));
    let with = |dirs: Option<String>| {
        Dirs::with(&|k| match k {
            "HOME" => Some(home.to_string_lossy().into_owned()),
            "XDG_CONFIG_DIRS" => dirs.clone(),
            _ => None,
        })
        .theme
    };
    assert_eq!(
        with(Some(etc.to_string_lossy().into_owned())).as_deref(),
        Some("breeze-dark"),
        "kdedefaults beats /etc/xdg"
    );
    std::fs::remove_file(home.join(".config/kdedefaults/kdeglobals")).unwrap();
    assert_eq!(
        with(Some(etc.to_string_lossy().into_owned())).as_deref(),
        Some("from-etc")
    );
    assert_eq!(
        with(Some("/nonexistent".into())).as_deref(),
        Some("breeze"),
        "nothing sets it: Plasma's default"
    );
}

#[test]
fn an_absolute_icon_path_a_pixmap_and_a_bare_icon_name_all_resolve() {
    let t = Tree::new("fallbacks");
    let abs = t.0.join("opt/app/icon.png");
    t.file("opt/app/icon.png", b"abs")
        .desktop("abs.desktop", &format!("Icon={}", abs.display()))
        .file("share/pixmaps/legacy.png", b"pixmap")
        .desktop("legacy.desktop", "Icon=legacy")
        .file("share/icons/hicolor/32x32/apps/bare-name.png", b"bare");
    assert_eq!(lookup_in(&t.dirs(), "abs").unwrap(), png_url(b"abs"));
    assert_eq!(lookup_in(&t.dirs(), "legacy").unwrap(), png_url(b"pixmap"));
    // No .desktop file at all: the key (`application.icon-name`) is an icon name itself.
    assert_eq!(lookup_in(&t.dirs(), "bare-name").unwrap(), png_url(b"bare"));
}

#[test]
fn unknown_unsafe_empty_and_oversized_give_nothing() {
    let t = Tree::new("none");
    t.desktop("big.desktop", "Icon=big").file(
        "share/icons/hicolor/32x32/apps/big.png",
        &vec![0u8; 300 * 1024],
    );
    t.desktop("xpm.desktop", "Icon=old")
        .file("share/pixmaps/old.xpm", b"/* XPM */");
    let d = t.dirs();
    assert_eq!(lookup_in(&d, "big"), None, "over 256 KiB");
    assert_eq!(lookup_in(&d, "xpm"), None, "XPM is not read");
    assert_eq!(lookup_in(&d, "nothing-here"), None);
    assert_eq!(lookup_in(&d, ""), None);
    assert_eq!(lookup_in(&d, "../../etc/passwd"), None);
    assert_eq!(
        lookup_in(&d, "/etc/passwd"),
        None,
        "an absolute key is only an icon path when it is a png or svg"
    );
}

#[test]
fn flatpak_style_export_dirs_in_the_data_dirs_are_searched() {
    let t = Tree::new("flatpak");
    t.file(
        "fp/exports/share/applications/org.x.App.desktop",
        b"[Desktop Entry]\nIcon=org.x.App\n",
    )
    .file(
        "fp/exports/share/icons/hicolor/128x128/apps/org.x.App.png",
        b"flat",
    );
    let fp = t.0.join("fp/exports/share");
    let dirs =
        Dirs::with(&|k| (k == "XDG_DATA_DIRS").then(|| format!("/nonexistent:{}", fp.display())));
    assert_eq!(
        lookup_in(&dirs, "org.x.App").unwrap(),
        png_url(b"flat"),
        "only a 128 px icon: the last-resort sizes work"
    );
}
