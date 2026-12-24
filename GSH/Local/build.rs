use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=plane.ico");
    println!("cargo:rerun-if-changed=local.rc");
    let gnu = env::var("CARGO_CFG_TARGET_ENV").unwrap() == "gnu";
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join(if gnu {
        "local.o"
    } else {
        "local.res"
    });
    let status = if gnu {
        Command::new("windres")
            .args(["local.rc", "-O", "coff", "-o"])
            .arg(&out)
            .status()
    } else {
        Command::new("rc")
            .args(["/nologo", "/fo"])
            .arg(&out)
            .arg("local.rc")
            .status()
    };
    assert!(status
        .expect("Windows resource compiler (windres or rc)")
        .success());
    println!("cargo:rustc-link-arg={}", out.display());
}
