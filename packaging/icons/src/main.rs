//! Renders `crates/app/ui/app-icon.svg` into:
//! - `crates/app/app-icon.ico` (exe, installer and shortcut icon)
//! - `crates/app/toast-icon.png` (notifications)
//! - `packaging/windows/installer-*.bmp` (the installer's pages)

use std::fs;
use std::path::{Path, PathBuf};

use resvg::{tiny_skia, usvg};

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let svg = fs::read(root.join("crates/app/ui/app-icon.svg")).expect("read app-icon.svg");
    let tree = usvg::Tree::from_data(&svg, &usvg::Options::default(), &usvg::Resolvers::default())
        .expect("parse app-icon.svg");

    // Exe icon: one image per size Windows asks for. PNG for 256, BMP below.
    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    for size in [16, 20, 24, 32, 40, 48, 64, 128, 256] {
        let rgba = render(&tree, size).take_demultiplied();
        let image = ico::IconImage::from_rgba_data(size, size, rgba);
        dir.add_entry(ico::IconDirEntry::encode(&image).expect("encode icon"));
    }
    let ico_path = root.join("crates/app/app-icon.ico");
    dir.write(fs::File::create(&ico_path).expect("create app-icon.ico")).expect("write app-icon.ico");
    println!("wrote {}", ico_path.display());

    // The icon of notifications.
    let toast = root.join("crates/app/toast-icon.png");
    save_png(&render(&tree, 256), &toast);
    println!("wrote {}", toast.display());

    // The installer's first and last page: a panel in the logo's colors on
    // the left; Windows Installer writes black text on the white rest.
    let dialog = root.join("packaging/windows/installer-dialog.bmp");
    let mut page = backdrop(
        493,
        312,
        r##"<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1">
              <stop offset="0" stop-color="#00BEFE"/>
              <stop offset="0.5" stop-color="#1347FF"/>
              <stop offset="1" stop-color="#7F23FD"/>
            </linearGradient></defs>
            <rect width="164" height="312" fill="url(#g)"/>
            <rect x="26" y="100" width="112" height="112" rx="28" fill="#fff"/>"##,
    );
    draw(&tree, &mut page, 38.0, 112.0, 88.0);
    save_bmp(&page, &dialog);
    println!("wrote {}", dialog.display());

    // The strip above the progress: the text is on the left.
    let banner = root.join("packaging/windows/installer-banner.bmp");
    let mut strip = backdrop(493, 58, "");
    draw(&tree, &mut strip, 441.0, 9.0, 40.0);
    save_bmp(&strip, &banner);
    println!("wrote {}", banner.display());
}

fn render(tree: &usvg::Tree, size: u32) -> tiny_skia::Pixmap {
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("pixmap");
    let scale = size as f32 / tree.size().width();
    resvg::render(tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap
}

/// A white image with `shapes` (SVG) on it.
fn backdrop(width: u32, height: u32, shapes: &str) -> tiny_skia::Pixmap {
    let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">{shapes}</svg>"#);
    let mut pixmap = tiny_skia::Pixmap::new(width, height).expect("pixmap");
    pixmap.fill(tiny_skia::Color::WHITE);
    if !shapes.is_empty() {
        let tree =
            usvg::Tree::from_str(&svg, &usvg::Options::default(), &usvg::Resolvers::default()).expect("backdrop");
        resvg::render(&tree, tiny_skia::Transform::identity(), &mut pixmap.as_mut());
    }
    pixmap
}

/// Draws the logo `size` pixels wide at `x`, `y`.
fn draw(tree: &usvg::Tree, pixmap: &mut tiny_skia::Pixmap, x: f32, y: f32, size: f32) {
    let scale = size / tree.size().width();
    let place = tiny_skia::Transform::from_scale(scale, scale).post_translate(x, y);
    resvg::render(tree, place, &mut pixmap.as_mut());
}

/// Writes an opaque image as a 24-bit BMP, which Windows Installer needs.
fn save_bmp(pixmap: &tiny_skia::Pixmap, path: &Path) {
    let (width, height) = (pixmap.width(), pixmap.height());
    let stride = (width * 3).next_multiple_of(4);
    let size = stride * height;
    let mut out = Vec::with_capacity(54 + size as usize);
    out.extend(b"BM");
    for v in [54 + size, 0, 54, 40, width, height] {
        out.extend(v.to_le_bytes());
    }
    out.extend([1, 0, 24, 0]); // one plane, 24 bits per pixel
    for v in [0, size, 2835, 2835, 0, 0] {
        out.extend(v.to_le_bytes());
    }
    // Rows go from the bottom up, colors are blue, green, red.
    for row in pixmap.data().chunks((width * 4) as usize).rev() {
        out.extend(row.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        out.resize(out.len() + (stride - width * 3) as usize, 0);
    }
    fs::write(path, out).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

fn save_png(pixmap: &tiny_skia::Pixmap, path: &Path) {
    pixmap.save_png(path).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}
