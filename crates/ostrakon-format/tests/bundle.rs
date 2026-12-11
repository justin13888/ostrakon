//! End-to-end tests of the on-disk format.

use std::fs;
use std::io::Write;

use jiff::Timestamp;
use ostrakon_format::Error;
use ostrakon_format::Result;
use ostrakon_format::bundle::BundleMeta;
use ostrakon_format::envelope::Envelope;
use ostrakon_format::fingerprint::Identity;
use ostrakon_format::manifest::ToolInfo;
use ostrakon_format::repo::Journal;
use ostrakon_format::repo::Repo;
use ostrakon_format::repo::list_journals;
use ostrakon_format::repo::read_journal;
use proptest::prelude::*;
use serde_json::json;
use serde_json::value::RawValue;

fn meta() -> BundleMeta {
    BundleMeta {
        tool: ToolInfo {
            name: "test".into(),
            version: "0".into(),
            commit: None,
        },
        platform: "test".into(),
        profile: "test-v1".into(),
        account_id: None,
        note: String::new(),
    }
}

fn env(i: usize) -> Result<Envelope> {
    let raw = RawValue::from_string(format!(
        r#"{{"id":"{i}","content":"message {i} ✓","n":{i}.0}}"#
    ))
    .map_err(|e| Error::json("t", e))?;
    Envelope::new(
        &Identity,
        "test.thing",
        format!("test:{i}"),
        Timestamp::now(),
        json!({"route":"/x"}),
        raw,
    )
}

/// A `blob.fetched` record for `sha256` (adds it to the bundle's blob_refs).
fn fetched(sha256: &str) -> Result<Envelope> {
    Envelope::from_value(
        &Identity,
        "blob.fetched",
        format!("blob:{sha256}"),
        Timestamp::now(),
        json!({"route": "cdn"}),
        &json!({"sha256": sha256}),
    )
}

fn tmp() -> Result<tempfile::TempDir> {
    tempfile::tempdir().map_err(|e| Error::io("tmp", e))
}

#[test]
fn bundle_round_trip_multi_segment_and_verify() -> Result<()> {
    let dir = tmp()?;
    let repo = Repo::open_or_init(dir.path().join("repo"))?;
    assert!(dir.path().join("repo/FORMAT-v1.md").is_file());
    let blob = repo.blobs().put_bytes(b"attachment bytes")?;
    let mut w = repo.begin_bundle_with_segment_size(meta(), 200)?;
    let written: Vec<Envelope> = (0..10).map(env).collect::<Result<_>>()?;
    for e in &written {
        w.write(e)?;
    }
    w.write(&fetched(&blob.sha256)?)?;
    let bundle = w
        .seal(repo.blobs())?
        .ok_or_else(|| Error::Invalid("empty".into()))?;
    assert!(bundle.manifest.segments.len() > 1, "should roll segments");
    assert!(bundle.dir.join("FORMAT.md").is_file());
    assert!(bundle.manifest.spec_sha256.is_some());
    assert_eq!(bundle.manifest.record_count, 11);
    assert_eq!(
        bundle.manifest.blob_refs.iter().collect::<Vec<_>>(),
        vec![&blob.sha256]
    );

    let bundles = repo.bundles()?;
    assert_eq!(bundles.len(), 1);
    let read: Vec<Envelope> = bundles[0].records().collect::<Result<_>>()?;
    assert_eq!(read.len(), 11);
    for (a, b) in written.iter().zip(&read) {
        assert_eq!(a.data.get(), b.data.get());
        assert_eq!(a.identity(), b.identity());
    }
    let rep = bundles[0].verify(repo.blobs(), true);
    assert!(rep.problems.is_empty(), "{:?}", rep.problems);
    assert_eq!(rep.records, 11);
    Ok(())
}

#[test]
fn verify_detects_tampering_and_missing_blobs() -> Result<()> {
    let dir = tmp()?;
    let repo = Repo::open_or_init(dir.path())?;
    let blob = repo.blobs().put_bytes(b"x")?;
    let mut w = repo.begin_bundle(meta())?;
    w.write(&env(1)?)?;
    w.write(&fetched(&blob.sha256)?)?;
    let b = w
        .seal(repo.blobs())?
        .ok_or_else(|| Error::Invalid("empty".into()))?;
    fs::remove_file(repo.blobs().path(&blob.sha256)).map_err(|e| Error::io("rm", e))?;
    let seg = b.dir.join(&b.manifest.segments[0].path);
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(&seg)
        .map_err(|e| Error::io(&seg, e))?;
    f.write_all(b"junk").map_err(|e| Error::io(&seg, e))?;
    let rep = b.verify(repo.blobs(), true);
    assert!(
        rep.problems.iter().any(|p| p.contains("missing blob")),
        "{:?}",
        rep.problems
    );
    assert!(
        rep.problems.iter().any(|p| p.contains("records-00000")),
        "{:?}",
        rep.problems
    );
    // Dropping a file from SHA256SUMS (so `sha256sum -c` passes) is caught.
    let sums_path = b.dir.join("SHA256SUMS");
    let sums = fs::read_to_string(&sums_path).map_err(|e| Error::io(&sums_path, e))?;
    let kept: String = sums
        .lines()
        .filter(|l| !l.contains("records-"))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(&sums_path, kept).map_err(|e| Error::io(&sums_path, e))?;
    let rep = b.verify(repo.blobs(), false);
    assert!(
        rep.problems.iter().any(|p| p.contains("SHA256SUMS lists")),
        "{:?}",
        rep.problems
    );
    Ok(())
}

#[test]
fn empty_bundle_is_not_created_and_lock_is_exclusive() -> Result<()> {
    let dir = tmp()?;
    let repo = Repo::open_or_init(dir.path())?;
    assert!(matches!(Repo::open(dir.path()), Err(Error::Locked(_))));
    let w = repo.begin_bundle(meta())?;
    assert!(w.seal(repo.blobs())?.is_none());
    assert!(repo.bundles()?.is_empty());
    assert_eq!(
        fs::read_dir(repo.bundles_dir())
            .map_err(|e| Error::io("rd", e))?
            .count(),
        0
    );
    Ok(())
}

#[test]
fn journal_tolerates_truncated_tail() -> Result<()> {
    let dir = tmp()?;
    let repo = Repo::open_or_init(dir.path())?;
    let path = {
        let mut j = Journal::create(&repo.staging_dir())?;
        j.append(&env(1)?)?;
        j.append(&env(2)?)?;
        j.sync()?;
        j.path().to_path_buf()
    };
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .map_err(|e| Error::io(&path, e))?;
    f.write_all(br#"{"v":1,"type":"tes"#)
        .map_err(|e| Error::io(&path, e))?;
    assert_eq!(list_journals(&repo.staging_dir())?, vec![path.clone()]);
    assert_eq!(read_journal(&path)?.len(), 2);
    Ok(())
}

proptest! {
    #[test]
    fn envelope_preserves_arbitrary_json(s in "\\PC*", n in any::<i64>(), b in any::<bool>()) {
        let data = serde_json::to_string(&json!({"s": s, "n": n, "b": b, "nested": [s, {"x": n}]})).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let raw = RawValue::from_string(data.clone()).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let e = Envelope::new(&Identity, "t.t", "k", Timestamp::UNIX_EPOCH, json!({}), raw).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let line = e.to_line().map_err(|e| TestCaseError::fail(e.to_string()))?;
        prop_assert!(!line.contains('\n'));
        let back = Envelope::from_line(&line).map_err(|e| TestCaseError::fail(e.to_string()))?;
        prop_assert_eq!(back.data.get(), data.as_str());
        prop_assert!(back.verify_raw().is_ok());
        prop_assert_eq!(back.fingerprint, e.fingerprint);
    }
}

#[test]
fn newer_bundles_and_records_are_skipped_not_fatal() -> Result<()> {
    let dir = tmp()?;
    let repo = Repo::open_or_init(dir.path())?;
    let mut w = repo.begin_bundle(meta())?;
    w.write(&env(1)?)?;
    let b = w
        .seal(repo.blobs())?
        .ok_or_else(|| Error::Invalid("empty".into()))?;
    // A bundle from a future format version.
    let future = repo.bundles_dir().join("29990101T000000Z_FUTURE");
    fs::create_dir_all(&future).map_err(|e| Error::io(&future, e))?;
    fs::write(
        future.join("manifest.json"),
        r#"{"format":"ostrakon-bundle","format_version":2}"#,
    )
    .map_err(|e| Error::io(&future, e))?;
    fs::write(future.join("SHA256SUMS"), "").map_err(|e| Error::io(&future, e))?;
    let (ok, skipped) = repo.bundle_scan()?;
    assert_eq!(ok.len(), 1);
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    // A future-version record inside a segment is reported; reading continues.
    let seg = b.dir.join(&b.manifest.segments[0].path);
    let mut text = String::new();
    for r in ostrakon_format::segment::read_segment(&seg)? {
        text.push_str(&r?.to_line()?);
        text.push('\n');
    }
    let mixed = format!("{{\"v\":9,\"type\":\"x\"}}\n{text}");
    let path = dir.path().join("mixed.jsonl.zst");
    fs::write(
        &path,
        zstd::encode_all(mixed.as_bytes(), 3).map_err(|e| Error::io(&path, e))?,
    )
    .map_err(|e| Error::io(&path, e))?;
    let items: Vec<_> = ostrakon_format::segment::read_segment(&path)?.collect();
    assert_eq!(items.len(), 2);
    assert!(matches!(items[0], Err(Error::UnsupportedVersion(_))));
    assert!(items[1].is_ok());
    Ok(())
}

/// A record with an envelope field this reader does not know is skipped and
/// reported, so resealing can never drop it; known records round-trip byte
/// for byte.
#[test]
fn unknown_envelope_fields_are_never_dropped() -> Result<()> {
    let line = env(1)?.to_line()?;
    assert_eq!(Envelope::from_line(&line)?.to_line()?, line);
    let extra = line.replacen(",\"fp_alg\":", ",\"future\":1,\"fp_alg\":", 1);
    assert_ne!(extra, line);
    assert!(matches!(
        Envelope::from_line(&extra),
        Err(Error::UnsupportedVersion(_))
    ));
    Ok(())
}
