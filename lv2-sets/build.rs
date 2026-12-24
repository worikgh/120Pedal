//! Build the `lv2-catalogue` helper (c/lilv_shim.c) next to the CLI binary.
fn main() {
    println!("cargo:rerun-if-changed=c/lilv_shim.c");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let profile_dir = out_dir
        .ancestors()
        .nth(3)
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| out_dir.clone());
    let helper = profile_dir.join("lv2-catalogue");
    // pkg-config supplies the include paths (lilv's headers live under
    // /usr/include/lilv-0) and the link flags
    let flags = std::process::Command::new("pkg-config")
        .args(["--cflags", "--libs", "lilv-0"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .unwrap_or_else(|| vec!["-l".into(), "lilv-0".into()]);
    let status = std::process::Command::new("cc")
        .args(["-O2", "-o"])
        .arg(&helper)
        .arg("c/lilv_shim.c")
        .args(&flags)
        .arg("-lm")
        .status();
    if status.map(|s| s.success()).unwrap_or(false) {
        println!("cargo:rustc-cfg=lv2_helper_built");
    } else {
        eprintln!("warning: could not build lv2-catalogue (is lilv-0 installed?)");
    }
}
