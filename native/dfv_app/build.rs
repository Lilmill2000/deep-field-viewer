fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    resource::link();
}

#[path = "resource.rs"]
mod resource;
