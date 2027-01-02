//! The DLL's name and version, as Windows shows them (`dfv_app/resource.rs`).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if let Some(object) = resource::object("dfv_thumbs", "dfv_thumbs.dll", "Deep Field Viewer, thumbnails for the Explorer", "") {
        println!("cargo:rustc-cdylib-link-arg={}", object.display());
    }
}

#[path = "../dfv_app/resource.rs"]
mod resource;
