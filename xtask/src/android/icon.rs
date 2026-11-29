//! `cargo xtask android icon [--check]`: the phone's adaptive launcher icon, generated from the
//! app's source art ([`SOURCE`], the desktop's `icon.svg`).
//!
//! A launcher masks an adaptive icon's 108dp canvas to a shape of its choosing (on a Pixel a
//! circle of about 72dp), and only the centre 66dp circle is promised to show. So the icon is
//! split as Android designs it: the background is the source's square colour, and the
//! foreground is the source's white bars alone, on transparent, scaled so their widest extent
//! is [`BARS_EXTENT_DP`] and every point lies inside [`SAFE_RADIUS_DP`]. The same bars are the
//! monochrome layer that themed icons tint. All three are vector drawables, so no density sizes
//! exist to keep in step.
//!
//! The older-launcher bitmaps (`mipmap-*/ic_launcher.png`, `ic_launcher_round.png`) are left as
//! they are: minSdk 26 means every launcher reads the adaptive icon.
//!
//! The parser reads only the shapes this art uses and fails on anything else: the first
//! `<rect>` is the square (its `fill` the background colour), and every `<rect>` inside the
//! `<g fill="#FFFFFF">` group is a bar whose corner radius is half its width (a stadium).

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

/// The source art, relative to the repo root.
pub const SOURCE: &str = "apps/desktop/src-tauri/icons/icon.svg";

/// The Android resource folder, relative to the repo root.
const RES: &str = "apps/android/src-tauri/gen/android/app/src/main/res";

/// Side of an adaptive icon's canvas, in dp.
const CANVAS_DP: f64 = 108.0;

/// The bars' widest extent on the canvas, in dp (about 52% of it; the owner asked for the
/// white bits to sit well inside the launcher's circle).
pub const BARS_EXTENT_DP: f64 = 56.0;

/// Radius of the circle every launcher shows whole, in dp (Android's 66dp safe zone).
pub const SAFE_RADIUS_DP: f64 = 33.0;

/// Files generated, relative to [`RES`].
const FOREGROUND: &str = "drawable/ic_launcher_foreground.xml";
const BACKGROUND: &str = "values/ic_launcher_background.xml";
const ADAPTIVE: &str = "mipmap-anydpi-v26/ic_launcher.xml";

/// Files that would shadow or duplicate the generated foreground: refused by the check.
const STALE: &[&str] = &[
    "drawable-v24/ic_launcher_foreground.xml",
    "drawable/ic_launcher_background.xml",
    "mipmap-mdpi/ic_launcher_foreground.png",
    "mipmap-hdpi/ic_launcher_foreground.png",
    "mipmap-xhdpi/ic_launcher_foreground.png",
    "mipmap-xxhdpi/ic_launcher_foreground.png",
    "mipmap-xxxhdpi/ic_launcher_foreground.png",
];

/// One white bar of the source art, in its own units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bar {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// What the generator reads from the source art.
#[derive(Debug, Clone, PartialEq)]
pub struct Art {
    /// The square's colour, `#RRGGBB`.
    pub background: String,
    pub bars: Vec<Bar>,
}

/// Reads [`Art`] from the SVG text; anything outside the expected shapes is an error.
pub fn parse(svg: &str) -> Result<Art> {
    let mut background = None;
    let mut bars = Vec::new();
    let mut in_bars = false;
    for tag in svg.split('<').skip(1) {
        let tag = tag.split('>').next().unwrap_or("").trim();
        if tag.starts_with("/g") {
            in_bars = false;
        } else if let Some(rest) = tag.strip_prefix("g ") {
            ensure!(
                attr(rest, "fill")?.eq_ignore_ascii_case("#FFFFFF"),
                "{SOURCE}: only a white group of bars is expected"
            );
            in_bars = true;
        } else if let Some(rest) = tag.strip_prefix("rect ") {
            if in_bars {
                let bar = Bar {
                    x: num(rest, "x")?,
                    y: num(rest, "y")?,
                    width: num(rest, "width")?,
                    height: num(rest, "height")?,
                };
                ensure!(
                    num(rest, "rx")? == bar.width / 2.0 && bar.height >= bar.width,
                    "{SOURCE}: a bar is not an upright stadium (rx = width / 2)"
                );
                bars.push(bar);
            } else {
                ensure!(background.is_none(), "{SOURCE}: more than one square");
                let fill = attr(rest, "fill")?;
                ensure!(
                    fill.len() == 7
                        && fill.starts_with('#')
                        && fill[1..].bytes().all(|b| b.is_ascii_hexdigit()),
                    "{SOURCE}: the square's fill is not #RRGGBB"
                );
                background = Some(fill.to_ascii_uppercase());
            }
        } else if !(tag.starts_with("svg") || tag.starts_with("/svg") || tag.starts_with('?')) {
            bail!("{SOURCE}: unexpected element <{tag}>");
        }
    }
    let background = background.context("no square in the source art")?;
    ensure!(!bars.is_empty(), "{SOURCE}: no bars");
    Ok(Art { background, bars })
}

/// The value of attribute `name` in a tag's attribute text (matched after white space, so
/// `x` never matches inside `rx`).
fn attr(tag: &str, name: &str) -> Result<String> {
    let key = format!("{name}=\"");
    let rest = tag
        .split_whitespace()
        .find_map(|part| part.strip_prefix(&key))
        .with_context(|| format!("{SOURCE}: attribute {name} missing"))?;
    let end = rest.find('"').context("unterminated attribute")?;
    Ok(rest[..end].to_string())
}

fn num(tag: &str, name: &str) -> Result<f64> {
    let text = attr(tag, name)?;
    let value: f64 = text
        .parse()
        .with_context(|| format!("{SOURCE}: {name}=\"{text}\" is not a number"))?;
    ensure!(value.is_finite(), "{SOURCE}: {name} is not finite");
    Ok(value)
}

/// Maps source units to canvas dp: the bars' bounding box is centred, its larger side
/// [`BARS_EXTENT_DP`].
#[derive(Debug, Clone, Copy)]
pub struct Fit {
    cx: f64,
    cy: f64,
    scale: f64,
}

impl Fit {
    pub fn of(bars: &[Bar]) -> Fit {
        let left = bars.iter().map(|b| b.x).fold(f64::INFINITY, f64::min);
        let top = bars.iter().map(|b| b.y).fold(f64::INFINITY, f64::min);
        let right = bars
            .iter()
            .map(|b| b.x + b.width)
            .fold(f64::NEG_INFINITY, f64::max);
        let bottom = bars
            .iter()
            .map(|b| b.y + b.height)
            .fold(f64::NEG_INFINITY, f64::max);
        Fit {
            cx: (left + right) / 2.0,
            cy: (top + bottom) / 2.0,
            scale: BARS_EXTENT_DP / (right - left).max(bottom - top),
        }
    }

    fn x(&self, x: f64) -> f64 {
        CANVAS_DP / 2.0 + (x - self.cx) * self.scale
    }

    fn y(&self, y: f64) -> f64 {
        CANVAS_DP / 2.0 + (y - self.cy) * self.scale
    }

    /// The farthest point of any bar from the canvas centre, in dp: a stadium's farthest
    /// point lies on one of its two end circles.
    pub fn farthest(&self, bars: &[Bar]) -> f64 {
        let mid = CANVAS_DP / 2.0;
        bars.iter()
            .flat_map(|b| {
                let r = b.width / 2.0;
                let x = self.x(b.x + r);
                [b.y + r, b.y + b.height - r]
                    .map(|y| (x - mid).hypot(self.y(y) - mid) + r * self.scale)
            })
            .fold(0.0, f64::max)
    }
}

/// A number for a path: two decimals, trailing zeros dropped.
fn dp(value: f64) -> String {
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".into()
    } else {
        text.into()
    }
}

/// The foreground and monochrome vector: the bars in white on transparent.
pub fn foreground(art: &Art) -> String {
    let fit = Fit::of(&art.bars);
    let mut paths = String::new();
    for b in &art.bars {
        let r = b.width / 2.0 * fit.scale;
        let (left, right) = (fit.x(b.x), fit.x(b.x + b.width));
        let (top, bottom) = (fit.y(b.y) + r, fit.y(b.y + b.height) - r);
        let r = dp(r);
        paths.push_str(&format!(
            "    <path\n        android:fillColor=\"#FFFFFF\"\n        android:pathData=\"M{l},{t}A{r},{r} 0,0 1,{rt},{t}L{rt},{b}A{r},{r} 0,0 1,{l},{b}Z\" />\n",
            l = dp(left),
            rt = dp(right),
            t = dp(top),
            b = dp(bottom),
        ));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- Generated by `cargo xtask android icon` from {SOURCE}: do not edit. -->\n<vector xmlns:android=\"http://schemas.android.com/apk/res/android\"\n    android:width=\"108dp\"\n    android:height=\"108dp\"\n    android:viewportWidth=\"108\"\n    android:viewportHeight=\"108\">\n{paths}</vector>\n"
    )
}

/// The background colour resource.
pub fn background(art: &Art) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- Generated by `cargo xtask android icon` from {SOURCE}: do not edit. -->\n<resources>\n  <color name=\"ic_launcher_background\">{}</color>\n</resources>\n",
        art.background
    )
}

/// The adaptive icon: background colour, foreground bars, the same bars as the monochrome
/// layer for themed icons.
pub fn adaptive() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- Generated by `cargo xtask android icon` from {SOURCE}: do not edit. -->\n<adaptive-icon xmlns:android=\"http://schemas.android.com/apk/res/android\">\n  <background android:drawable=\"@color/ic_launcher_background\"/>\n  <foreground android:drawable=\"@drawable/ic_launcher_foreground\"/>\n  <monochrome android:drawable=\"@drawable/ic_launcher_foreground\"/>\n</adaptive-icon>\n"
    )
}

/// Every generated file, relative to [`RES`], with its text.
pub fn generated(art: &Art) -> [(&'static str, String); 3] {
    [
        (FOREGROUND, foreground(art)),
        (BACKGROUND, background(art)),
        (ADAPTIVE, adaptive()),
    ]
}

/// Writes the icon files (removing the template's stale ones), or with `check` only compares
/// them; returns whether everything matched.
pub fn run(root: &Path, check: bool) -> Result<bool> {
    let svg =
        std::fs::read_to_string(root.join(SOURCE)).with_context(|| format!("reading {SOURCE}"))?;
    let art = parse(&svg)?;
    let fit = Fit::of(&art.bars);
    let far = fit.farthest(&art.bars);
    ensure!(
        far <= SAFE_RADIUS_DP,
        "the bars reach {far:.1}dp from the centre, outside the {SAFE_RADIUS_DP}dp safe zone"
    );
    let res = root.join(RES);
    let mut ok = true;
    for (rel, text) in generated(&art) {
        let path = res.join(rel);
        let current = std::fs::read(&path).ok();
        if current.as_deref() == Some(text.as_bytes()) {
            continue;
        }
        if check {
            eprintln!("xtask android icon: {RES}/{rel} differs from {SOURCE}");
            ok = false;
        } else {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, text).with_context(|| format!("writing {rel}"))?;
            println!("xtask android icon: wrote {RES}/{rel}");
        }
    }
    for rel in STALE {
        let path = res.join(rel);
        if path.exists() {
            if check {
                eprintln!("xtask android icon: {RES}/{rel} would shadow the generated icon");
                ok = false;
            } else {
                std::fs::remove_file(&path).with_context(|| format!("removing {rel}"))?;
                println!("xtask android icon: removed {RES}/{rel}");
            }
        }
    }
    if ok {
        println!(
            "xtask android icon: ok ({} bars, {far:.1}dp from the centre at most, background {})",
            art.bars.len(),
            art.background
        );
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .to_path_buf()
    }

    #[test]
    fn android_icon_committed_files_match_the_source_art() {
        assert!(
            run(&repo_root(), true).expect("icon check runs"),
            "run `cargo xtask android icon` and commit the result"
        );
    }

    #[test]
    fn android_icon_reads_the_square_colour_and_every_bar() {
        let svg = std::fs::read_to_string(repo_root().join(SOURCE)).unwrap();
        let art = parse(&svg).unwrap();
        assert_eq!(art.background, "#0F6CBD");
        assert_eq!(art.bars.len(), 5);
        assert_eq!(
            art.bars[0],
            Bar {
                x: 232.0,
                y: 432.0,
                width: 88.0,
                height: 160.0
            }
        );
    }

    #[test]
    fn android_icon_bars_fit_the_safe_zone_at_their_extent() {
        let svg = std::fs::read_to_string(repo_root().join(SOURCE)).unwrap();
        let art = parse(&svg).unwrap();
        let fit = Fit::of(&art.bars);
        let far = fit.farthest(&art.bars);
        assert!(far <= SAFE_RADIUS_DP, "{far}");
    }

    // Not shrunk to nothing either: about half the canvas, as asked.
    const _: () = assert!(BARS_EXTENT_DP / CANVAS_DP > 0.5 && BARS_EXTENT_DP / CANVAS_DP < 0.55);

    #[test]
    fn android_icon_farthest_point_is_an_end_cap() {
        // One bar 2 wide and 10 tall, centred: scale 56 / 10, so its end caps' outer points
        // are 28dp from the centre.
        let bars = [Bar {
            x: -1.0,
            y: -5.0,
            width: 2.0,
            height: 10.0,
        }];
        let far = Fit::of(&bars).farthest(&bars);
        assert!((far - 28.0).abs() < 1e-9, "{far}");
    }

    #[test]
    fn android_icon_refuses_shapes_it_does_not_know() {
        let ok = r##"<svg><rect x="0" y="0" width="9" height="9" rx="2" fill="#0F6CBD"/><g fill="#FFFFFF"><rect x="1" y="1" width="2" height="4" rx="1"/></g></svg>"##;
        assert!(parse(ok).is_ok());
        for bad in [
            ok.replace("rx=\"1\"", "rx=\"0.5\""),
            ok.replace("<g fill=\"#FFFFFF\">", "<g fill=\"#000000\">"),
            ok.replace("</g>", "<circle r=\"1\"/></g>"),
            ok.replace("fill=\"#0F6CBD\"", "fill=\"blue\""),
            ok.replace("width=\"2\"", "width=\"two\""),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn android_icon_paths_are_stadiums_on_the_canvas() {
        let bars = vec![Bar {
            x: -1.0,
            y: -5.0,
            width: 2.0,
            height: 10.0,
        }];
        let art = Art {
            background: "#000000".into(),
            bars,
        };
        let text = foreground(&art);
        // Scale 5.6: x 48.4..59.6, radius 5.6, straight part 31.6..76.4.
        assert!(
            text.contains("M48.4,31.6A5.6,5.6 0,0 1,59.6,31.6L59.6,76.4A5.6,5.6 0,0 1,48.4,76.4Z"),
            "{text}"
        );
    }
}
