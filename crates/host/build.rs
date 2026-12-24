fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-lib=va");
    println!("cargo:rustc-link-lib=va-drm");
    println!("cargo:rustc-link-lib=EGL");
    println!("cargo:rustc-link-lib=gbm");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    bindgen::Builder::default()
        .header_contents("va_wrap.h", "#include <va/va.h>\n#include <va/va_drmcommon.h>\n#include <va/va_vpp.h>\n")
        .allowlist_function("va(CreateSurfaces|DestroySurfaces|CreateConfig|DestroyConfig|CreateContext|DestroyContext|CreateBuffer|DestroyBuffer|BeginPicture|RenderPicture|EndPicture|SyncSurface|ErrorStr|ExportSurfaceHandle|QueryVendorString|MaxNumEntrypoints|QueryConfigEntrypoints|MaxNumImageFormats|QueryImageFormats|CreateImage|DestroyImage|MapBuffer|UnmapBuffer|PutImage)")
        .allowlist_type("VA.*|_VA.*")
        .allowlist_var("VA_.*")
        .derive_default(true)
        .layout_tests(false)
        .generate()
        .expect("bindgen libva")
        .write_to_file(out.join("va.rs"))
        .unwrap();
    // Fedora keeps FFmpeg's headers in a folder of their own.
    let include = std::process::Command::new("pkg-config").args(["--cflags-only-I", "libavutil"]).output()
        .map(|found| String::from_utf8_lossy(&found.stdout).into_owned()).unwrap_or_default();
    bindgen::Builder::default()
        .clang_args(include.split_whitespace())
        .header_contents("hdr_wrap.h", "#include <libavutil/mastering_display_metadata.h>\n")
        .allowlist_function("av_(mastering_display|content_light)_metadata_create_side_data")
        .allowlist_type("AVMasteringDisplayMetadata|AVContentLightMetadata|AVRational")
        .layout_tests(false).generate().expect("bindgen HDR metadata")
        .write_to_file(out.join("hdr.rs")).unwrap();

}
