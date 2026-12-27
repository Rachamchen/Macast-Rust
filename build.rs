fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("icon.o");
    match std::process::Command::new("windres")
        .args(["app.rc", "-O", "coff", "-o"])
        .arg(&out)
        .status()
    {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg={}", out.display());
        }
        Ok(status) => {
            println!(
                "cargo:warning=windres failed with {status}, building without the custom icon"
            );
        }
        Err(error) => {
            println!(
                "cargo:warning=windres is unavailable ({error}), building without the custom icon"
            );
        }
    };
}
