//! Embedded static assets served by the browser workspace. Inlined via
//! `include_str!` so the binary stays self-contained — no runtime
//! filesystem lookup, no separate asset directory to ship.

pub const INDEX_HTML: &str = include_str!("assets/index.html");
pub const STYLE_CSS: &str = include_str!("assets/style.css");
pub const APP_JS: &str = include_str!("assets/app.js");
pub const MANIFEST: &str = include_str!("assets/manifest.webmanifest");
pub const ICON_SVG: &str = include_str!("assets/icon.svg");
