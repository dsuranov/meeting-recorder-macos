fn main() {
    // ggml-metal uses Apple's OS availability checks. Rust links its own
    // compiler builtins, so include the matching Clang availability runtime.
    let output = std::process::Command::new("xcrun")
        .args(["clang", "--print-file-name=libclang_rt.osx.a"])
        .output()
        .expect("Xcode Command Line Tools");
    let runtime = String::from_utf8(output.stdout).expect("Clang runtime path");
    assert!(
        output.status.success() && std::path::Path::new(runtime.trim()).is_file(),
        "Missing macOS Clang runtime"
    );
    println!("cargo:rustc-link-arg={}", runtime.trim());
    tauri_build::build();
}
