// Renders an SVG to a square PNG: cargo run --example icon -- in.svg out.png 1024
use resvg::usvg::{self, TreeParsing};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let size: u32 = a[3].parse().unwrap();
    let tree = usvg::Tree::from_data(&std::fs::read(&a[1]).unwrap(), &usvg::Options::default()).unwrap();
    let tree = resvg::Tree::from_usvg(&tree);
    let mut pix = resvg::tiny_skia::Pixmap::new(size, size).unwrap();
    let s = size as f32 / tree.size.width();
    tree.render(resvg::tiny_skia::Transform::from_scale(s, s), &mut pix.as_mut());
    pix.save_png(&a[2]).unwrap();
}
