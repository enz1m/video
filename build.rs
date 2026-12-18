//! Build the EGL texture export bridge.
fn main() {
    println!("cargo:rerun-if-changed=src/app/export.c");
    let mut build = cc::Build::new();
    for package in ["gstreamer-gl-1.0", "egl", "gbm", "gl"] {
        let library = pkg_config::probe_library(package).expect("GStreamer GL and EGL headers");
        build.includes(library.include_paths);
    }
    build.file("src/app/export.c").compile("video_export");
}
