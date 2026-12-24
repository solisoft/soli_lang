//! macOS AppKit + WKWebView shell templates.
//!
//! `main.swift` takes no substitution: the name, the URL and the scheme are
//! read from `Info.plist` at run time, so a quote in an app name cannot break
//! the Swift source.

pub const README: &str = include_str!("macos/README.txt");
pub const INFO_PLIST: &str = include_str!("macos/Info.plist");
pub const MAIN_SWIFT: &str = include_str!("macos/main.swift");
pub const BUILD_SH: &str = include_str!("macos/build.sh");
pub const DMG_BACKGROUND: &str = include_str!("macos/dmg-background.swift");
pub const GITIGNORE: &str = include_str!("macos/gitignore.tmpl");
