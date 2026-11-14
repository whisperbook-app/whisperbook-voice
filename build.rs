fn main() {
    println!("cargo:rerun-if-changed=native/supertonic.c");
    println!("cargo:rerun-if-changed=native/sherpa-onnx-c-api-2.0.1.h");
    cc::Build::new()
        .file("native/supertonic.c")
        .compile("wb_supertonic_config");
}
