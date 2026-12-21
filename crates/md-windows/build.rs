//! Embeds the design's tray icons (`design/icons/tray`, spec § 6) when the `tray` feature is on.

use std::fmt::Write as _;
use std::path::PathBuf;

fn main() {
    if std::env::var_os("CARGO_FEATURE_TRAY").is_none() {
        return;
    }
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../design/icons/tray");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut out = String::new();
    for (name, dir) in [("LIGHT_TASKBAR", "on-light-taskbar"), ("DARK_TASKBAR", "on-dark-taskbar")] {
        let file = |f: &str| {
            let p = root.join(dir).join(format!("{f}.ico"));
            assert!(p.exists(), "missing design icon {}", p.display());
            format!("include_bytes!({:?})", p.display().to_string())
        };
        let series =
            |prefix: &str| (0..32).map(|i| file(&format!("{prefix}-{i:02}"))).collect::<Vec<_>>().join(",\n");
        writeln!(
            out,
            "static {name}: IconSet = IconSet {{\n connected: [{}],\n connecting: [{}],\n number: [{}],\n in_use: {},\n not_found: {},\n released: {},\n}};",
            series("connected"),
            series("connecting"),
            series("number"),
            file("in-use"),
            file("not-found"),
            file("released"),
        )
        .unwrap();
    }
    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("tray_icons.rs");
    std::fs::write(dest, out).unwrap();
}
