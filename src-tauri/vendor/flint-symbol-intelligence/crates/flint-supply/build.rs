fn main() {
    // Runtime sources shared via #[path] only compile their supply-facing APIs.
    println!("cargo:rustc-cfg=flint_supply_build");
}
