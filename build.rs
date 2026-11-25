use std::path::PathBuf;
use std::{env, fs};
use xdgen::{App, Context, FluentString};

fn main() {
    // The progress evidence cases (src/operation/progress_evidence.rs) are built on request
    println!("cargo::rustc-check-cfg=cfg(progress_evidence)");
    println!("cargo::rerun-if-env-changed=PROGRESS_EVIDENCE");
    if env::var_os("PROGRESS_EVIDENCE").is_some() {
        println!("cargo::rustc-cfg=progress_evidence");
    }
    // Naming a rerun trigger turns off Cargo's default of rerunning on any package change
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=i18n");
    println!("cargo::rerun-if-changed=res");

    let id = "com.system76.CosmicFiles";
    let ctx = Context::new("i18n", env::var("CARGO_PKG_NAME").unwrap()).unwrap();
    let app = App::new(FluentString("cosmic-files"))
        .comment(FluentString("comment"))
        .keywords(FluentString("keywords"));
    let output = PathBuf::from("target/xdgen");
    fs::create_dir_all(&output).unwrap();
    fs::write(
        output.join(format!("{}.desktop", id)),
        app.expand_desktop(format!("res/{}.desktop", id), &ctx)
            .unwrap(),
    )
    .unwrap();
    fs::write(
        output.join(format!("{}.metainfo.xml", id)),
        app.expand_metainfo(format!("res/{}.metainfo.xml", id), &ctx)
            .unwrap(),
    )
    .unwrap();
}
