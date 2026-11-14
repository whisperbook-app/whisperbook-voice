fn main() {
    println!("cargo:rerun-if-changed=native/supertonic.c");
    println!("cargo:rerun-if-changed=native/sherpa-onnx-c-api-2.0.1.h");
    println!("cargo:rerun-if-changed=native/piper.c");
    println!("cargo:rerun-if-changed=native/sherpa-onnx-c-api-1.13.8.h");
    cc::Build::new()
        .file("native/supertonic.c")
        .file("native/piper.c")
        .compile("wb_supertonic_config");
}
