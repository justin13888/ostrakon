//! Embed the git commit (and whether the tree had uncommitted changes) so
//! every captured record and every bundle names the exact build that made it.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() {
    println!("cargo:rerun-if-env-changed=OSTRAKON_GIT_COMMIT");
    // HEAD's file only names the branch; the reflog changes on every commit,
    // checkout and reset, and the index on every staged change.
    for f in ["HEAD", "logs/HEAD", "index"] {
        if let Some(p) = git(&["rev-parse", "--path-format=absolute", "--git-path", f]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    if std::env::var_os("OSTRAKON_GIT_COMMIT").is_some() {
        return;
    }
    if let Some(head) = git(&["rev-parse", "HEAD"]) {
        let dirty =
            git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
        let commit = if dirty { format!("{head}-dirty") } else { head };
        println!("cargo:rustc-env=OSTRAKON_GIT_COMMIT={commit}");
    }
}
