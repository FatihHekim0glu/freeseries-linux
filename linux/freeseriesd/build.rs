// The commit a build came from, for `hello`, `about` and bug reports: the same as the Windows shell's
// build.rs. `FREESERIES_COMMIT` in the environment wins (a packaged build from a tarball has no git).
fn main() {
    println!("cargo:rerun-if-env-changed=FREESERIES_COMMIT");
    let commit = std::env::var("FREESERIES_COMMIT")
        .ok()
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| {
            git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into())
        });
    println!("cargo:rustc-env=FREESERIES_COMMIT={commit}");
    // RELR: the ~6000 relative relocations of a PIE take 1.5 kB instead of 136 kB of .rela.dyn, which the
    // loader reads (and keeps resident) at every start. glibc >= 2.36, binutils >= 2.38 or lld >= 15.
    println!("cargo:rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");
    // A worktree keeps HEAD and its log in its own git dir; a commit or checkout rewrites logs/HEAD.
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={dir}/HEAD");
        println!("cargo:rerun-if-changed={dir}/logs/HEAD");
    }
}

fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}
