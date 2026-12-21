//! Renders `crates/app/ui/app-icon.svg` into:
//! - `crates/app/app-icon.ico` (exe icon and installer icon)
//! - `packaging/windows/Assets/*.png` (MSIX logos)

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

    // MSIX logos. Plain names are the scale-100 defaults; resources.pri
    // (built by package.ps1) picks the sized variants.
    let assets = root.join("packaging/windows/Assets");
    fs::create_dir_all(&assets).expect("create Assets");
    let mut logos = vec![
        ("Square44x44Logo.png".to_string(), 44),
        ("Square150x150Logo.png".to_string(), 150),
        ("Square150x150Logo.scale-200.png".to_string(), 300),
        ("StoreLogo.png".to_string(), 50),
        ("StoreLogo.scale-200.png".to_string(), 100),
    ];
    for size in [16, 24, 32, 48, 256] {
        logos.push((format!("Square44x44Logo.targetsize-{size}.png"), size));
        logos.push((format!("Square44x44Logo.targetsize-{size}_altform-unplated.png"), size));
    }
    for (name, size) in logos {
        save_png(&render(&tree, size), &assets.join(name));
    }
    println!("wrote {}", assets.display());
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
