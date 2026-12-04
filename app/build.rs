fn main() {
    // The exe icon (resource 1, also used for the tray and windows) and the application manifest.
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/whisper_flow.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    embed_resource::compile("app.rc", embed_resource::NONE).manifest_required().unwrap();
}
