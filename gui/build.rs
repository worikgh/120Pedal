//! Build the tiny `lv2-catalogue` helper (lilv scan) next to the GUI binary.
//!
//! The helper is a plain C program linked against the system lilv (the same
//! library `mod-host` uses).  It is run in a child process by the GUI's
//! worker thread so a slow plugin never blocks the touch screen.  If lilv is
//! not installed the build still succeeds and the GUI shows an empty
//! catalogue state.
fn build_helper(src: &str, helper_name: &str) {
    println!("cargo:rerun-if-changed={src}");
    // OUT_DIR = <target>/<profile>/build/<pkg>-<hash>/out ; the binary is
    // <target>/<profile>/<bin>
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let profile_dir = out_dir
        .ancestors()
        .nth(3)
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| out_dir.clone());
    let helper = profile_dir.join(helper_name);
    let flags = std::process::Command::new("pkg-config")
        .args(["--cflags", "--libs", "lilv-0"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .unwrap_or_else(|| vec!["-l".into(), "lilv-0".into()]);
    let status = std::process::Command::new("cc")
        .args(["-O2", "-Wall", "-o"])
        .arg(&helper)
        .arg(src)
        .args(&flags)
        .arg("-lm")
        .status();
    if status.map(|s| s.success()).unwrap_or(false) {
        println!("cargo:rustc-cfg=lv2_helper_built");
    } else {
        eprintln!("warning: could not build {helper_name} (is lilv-0 installed?)");
    }
}

fn main() {
    build_helper("src/lv2/lilv_shim.c", "lv2-catalogue");
}
