fn main() {
    println!("cargo:rerun-if-changed=assets/armin.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/armin.ico").set("ProductName", "Armin").set("FileDescription", "Armin");
    res.compile().expect("could not add the icon and version details");
}
