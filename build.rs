fn main() {
    println!("cargo:rerun-if-changed=native/supertonic.c");
    println!("cargo:rerun-if-changed=native/sherpa-onnx-c-api-2.0.1.h");

    let mut build = cc::Build::new();
    build.file("native/supertonic.c");

    if std::env::var_os("CARGO_FEATURE_PIPER").is_some() {
        println!("cargo:rerun-if-changed=native/piper.c");
        println!("cargo:rerun-if-changed=native/sherpa-onnx-c-api-1.13.8.h");
        build.file("native/piper.c");
    }

    build.compile("wb_supertonic_config");
}
