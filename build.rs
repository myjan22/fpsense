fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let mut r = winresource::WindowsResource::new();
    r.set_icon("assets/icon.ico").set("ProductName", "FPSense").set("FileDescription", "FPSense");
    r.compile().expect("resource compiler (rc.exe) from the Windows SDK is required");
}
