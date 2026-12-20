fn main() {
    // Force MSVC to load the libFuzzer archive member that supplies main().
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=package=/INCLUDE:main");
    }
}
