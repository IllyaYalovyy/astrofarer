use std::path::{Path, PathBuf};
use std::process::Command;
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
    // In-repo inputs of the binary. An edit to any of them, staged or not, must re-evaluate the
    // dirty state of the build identity (see git_identity)
    for path in [
        "build.rs",
        "i18n",
        "res",
        "src",
        "astrofarer-core",
        "Cargo.toml",
        "Cargo.lock",
        "i18n.toml",
        "rust-toolchain.toml",
    ] {
        println!("cargo::rerun-if-changed={path}");
    }
    // The override for the build identity shown in About and by --version (see src/about.rs)
    println!("cargo::rerun-if-env-changed=ASTROFARER_BUILD_ID");
    git_identity();

    let id = "io.github.IllyaYalovyy.Astrofarer";
    let ctx = Context::new("i18n", env::var("CARGO_PKG_NAME").unwrap()).unwrap();
    let app = App::new(FluentString("app-name"))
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

/// Runs `git` in `dir` and returns its trimmed output, or `None` when git is missing or fails.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Passes the Git identity of the source to the build, as `ASTROFARER_GIT_HASH`,
/// `ASTROFARER_GIT_DATE` and, for uncommitted changes, `ASTROFARER_GIT_DIRTY`. Nothing is set
/// without a Git checkout of this very package (for example a vendored package build), and a
/// missing `git` is the same as no checkout, so the build never needs the network or Git.
fn git_identity() {
    let dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    // A package unpacked inside some other repository is not that repository's commit
    let Some(top) = git(&dir, &["rev-parse", "--show-toplevel"]) else {
        return;
    };
    if fs::canonicalize(top).ok() != fs::canonicalize(&dir).ok() {
        return;
    }
    let (Some(hash), Some(date)) = (
        git(&dir, &["rev-parse", "--short", "HEAD"]),
        git(&dir, &["log", "-1", "--format=%cs", "HEAD"]),
    ) else {
        return;
    };
    println!("cargo::rustc-env=ASTROFARER_GIT_HASH={hash}");
    println!("cargo::rustc-env=ASTROFARER_GIT_DATE={date}");
    if git(&dir, &["status", "--porcelain"]).is_some_and(|status| !status.is_empty()) {
        println!("cargo::rustc-env=ASTROFARER_GIT_DIRTY=1");
    }

    // Rerun when HEAD moves: a checkout or detach changes HEAD, a commit changes the branch ref
    // (loose or packed), and staging changes the index
    let mut watched = vec![git(&dir, &["rev-parse", "--git-path", "HEAD"])];
    if let Some(head_ref) = git(&dir, &["symbolic-ref", "-q", "HEAD"]) {
        watched.push(git(&dir, &["rev-parse", "--git-path", &head_ref]));
    }
    watched.push(git(&dir, &["rev-parse", "--git-path", "packed-refs"]));
    watched.push(git(&dir, &["rev-parse", "--git-path", "index"]));
    for path in watched.into_iter().flatten() {
        // A missing file would make Cargo rerun on every build
        if dir.join(&path).exists() {
            println!("cargo::rerun-if-changed={path}");
        }
    }
}
