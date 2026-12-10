use std::{env, fs, path::PathBuf};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::write(out.join("memory.x"), include_bytes!("memory.x")).expect("write memory.x");
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory.x");
    // The cartridge embeds the Cyberdeck app + icon: rebuild when they change.
    println!("cargo:rerun-if-changed=../sdcard/apps/scope.elf");
    println!("cargo:rerun-if-changed=../apps/scope/scope.ico");
}
