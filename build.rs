fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("icon.o");
    let status = std::process::Command::new("windres")
        .args(["app.rc", "-O", "coff", "-o"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    println!("cargo:rustc-link-arg={}", out.display());
}
