fn main() {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git SHA");
    assert!(output.status.success());
    println!(
        "cargo:rustc-env=FONT_LAB_SHA={}",
        String::from_utf8(output.stdout).unwrap().trim()
    );
    println!("cargo:rerun-if-changed=../../.git/HEAD");
}
