fn main() {
    println!("cargo:rerun-if-changed=../build-support/build.rs");
    println!("cargo:rerun-if-env-changed=CAMEL_BUILD_SOURCE");

    let compiler = std::process::Command::new(std::env::var_os("RUSTC").expect("Cargo RUSTC"))
        .arg("--version")
        .output()
        .expect("query Rust compiler version");
    assert!(compiler.status.success(), "Rust compiler version query failed");
    let version = String::from_utf8(compiler.stdout).expect("Rust compiler version is UTF-8");
    println!("cargo:rustc-env=CAMEL_BUILD_RUSTC={}", version.trim());
    println!(
        "cargo:rustc-env=CAMEL_BUILD_TARGET={}",
        std::env::var("TARGET").expect("Cargo target")
    );
    if let Ok(source) = std::env::var("CAMEL_BUILD_SOURCE") {
        assert!(
            source.len() == 40
                && source
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "CAMEL_BUILD_SOURCE must be a full lowercase Git commit SHA"
        );
        println!("cargo:rustc-env=CAMEL_BUILD_SOURCE={source}");
    }
}
