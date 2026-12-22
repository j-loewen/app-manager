//! Renders `crates/app/ui/app-icon.svg` into:
//! - `crates/app/app-icon.ico` (exe, installer and shortcut icon)
//! - `crates/app/toast-icon.png` (notifications)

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
}

fn render(tree: &usvg::Tree, size: u32) -> tiny_skia::Pixmap {
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("pixmap");
    let scale = size as f32 / tree.size().width();
    resvg::render(tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap
}

fn save_png(pixmap: &tiny_skia::Pixmap, path: &Path) {
    pixmap.save_png(path).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}
