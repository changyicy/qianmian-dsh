fn main() {
    // Re-embed the launcher resources whenever the brand icon is updated.
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=icons/32x32.png");
    tauri_build::build()
}
