//! The real binary, end to end, against the fake Discord.

mod common;

use std::process::Command;

use common::*;

type R = Result<(), Box<dyn std::error::Error>>;

struct Cli {
    archive: std::path::PathBuf,
    base: String,
}

impl Cli {
    fn run(&self, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
        let out = Command::new(env!("CARGO_BIN_EXE_ostrakon"))
            .arg("--archive")
            .arg(&self.archive)
            .args(args)
            .env("DISCORD_TOKEN", "cli-test-token")
            .env("OSTRAKON_API_BASE", &self.base)
            .env("OSTRAKON_UNPACED_TESTS", "1")
            .output()?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if !out.status.success() {
            return Err(format!("ostrakon {args:?} failed:\n{stdout}\n{stderr}").into());
        }
        Ok(stdout)
    }
}

#[test]
fn cli_workflow() -> R {
    let (_rt, server, state) = start()?;
    let dir = tempfile::tempdir()?;
    let cli = Cli {
        archive: dir.path().join("a"),
        base: server.uri(),
    };

    assert!(
        cli.run(&["discover"])?
            .contains("1 DMs/group DMs, 1 relationships")
    );
    assert!(cli.run(&["channels"])?.contains("friend"));
    assert!(
        cli.run(&["fetch", "--all-dms"])?
            .contains("5 messages seen")
    );
    assert!(
        cli.run(&["select", "archive", "--channel", &DM.to_string()])?
            .contains("marked 5")
    );
    assert!(
        cli.run(&["commit", "--note", "cli"])?
            .contains("sealed bundle")
    );
    assert!(cli.run(&["commit"])?.contains("nothing new"));
    assert!(
        cli.run(&["verify", "--rehash-blobs"])?
            .contains("OK: 1 bundles")
    );
    assert!(
        cli.run(&["gaps"])?.contains("no gaps"),
        "fixtures match the strict models"
    );
    let stats = cli.run(&["stats"])?;
    assert!(stats.contains("messages 5 (archived 5)"), "{stats}");

    let jsonl = dir.path().join("m.jsonl");
    assert!(
        cli.run(&["export", "jsonl", jsonl.to_str().ok_or("path")?])?
            .contains("5 messages")
    );
    assert_eq!(std::fs::read_to_string(&jsonl)?.lines().count(), 5);
    let pq = dir.path().join("m.parquet");
    assert!(
        cli.run(&["export", "parquet", pq.to_str().ok_or("path")?])?
            .contains("5 messages")
    );
    assert!(std::fs::read(&pq)?.starts_with(b"PAR1"));
    let pack = dir.path().join("a.tar.zst");
    assert!(
        cli.run(&["pack", pack.to_str().ok_or("path")?])?
            .contains("1 bundles packed")
    );

    // Delete my own messages: dry run, then execute.
    cli.run(&["select", "delete", "--mine"])?;
    let plan = cli.run(&["delete"])?;
    assert!(
        plan.contains("dry run: 3 messages would be deleted"),
        "{plan}"
    );
    let live = cli.run(&["check-live"])?;
    assert!(live.contains("3 live, 0 gone"), "{live}");
    let out = cli.run(&["delete", "--execute", "--yes"])?;
    assert!(out.contains("3 deleted, 0 already gone, 0 failed"), "{out}");
    assert_eq!(state.lock().map_err(|_| "lock")?.deletes.len(), 3);
    assert!(cli.run(&["check-live"])?.contains("0 live, 3 gone"));
    assert!(cli.run(&["delete"])?.contains("dry run: 0 messages"));
    assert!(cli.run(&["reindex"])?.contains("bundles"));
    assert!(cli.run(&["verify"])?.contains("OK"));
    let gc = cli.run(&["gc", "--dry-run"])?;
    assert!(gc.contains("would remove 0"), "{gc}");
    Ok(())
}

/// `compare` needs no token, no network and no write access, creates
/// nothing, and fails when something is unexplained.
#[test]
fn compare_is_offline_and_fails_on_unexplained() -> R {
    let (_rt, server, _state) = start()?;
    let dir = tempfile::tempdir()?;
    let run = |archive: &std::path::Path, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ostrakon"))
            .arg("--archive")
            .arg(archive)
            .args(args)
            .env_remove("DISCORD_TOKEN")
            .env("OSTRAKON_API_BASE", "http://127.0.0.1:1")
            .output()
    };
    let full = Cli {
        archive: dir.path().join("full"),
        base: server.uri(),
    };
    full.run(&["discover"])?;
    let less = Cli {
        archive: dir.path().join("less"),
        base: server.uri(),
    };
    less.run(&["discover"])?;
    full.run(&["fetch", "--all-dms"])?;
    let other = full.archive.to_str().ok_or("path")?;
    let out = run(&less.archive, &["compare", "--with", other])?;
    assert!(!out.status.success());
    let text = String::from_utf8(out.stdout)?;
    let missing = text
        .lines()
        .filter(|l| l.starts_with("UNEXPLAINED\tmessage\t"))
        .count();
    assert_eq!(missing, 5, "one line each:\n{text}");
    let out = run(&full.archive, &["compare", "--with", other])?;
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout)?.contains("0 differences, 0 unexplained"));
    let nowhere = dir.path().join("nowhere");
    assert!(
        !run(&nowhere, &["compare", "--with", other])?
            .status
            .success()
    );
    assert!(!nowhere.exists(), "compare must not create an archive");
    assert!(!run(&full.archive, &["compare"])?.status.success());
    Ok(())
}
