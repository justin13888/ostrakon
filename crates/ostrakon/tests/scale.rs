//! Scale check (ignored by default): `cargo test -p ostrakon --test scale -- --ignored --nocapture`.
//! Run it under a memory cap (scripts/capped.sh) to prove memory stays bounded.

use std::time::Instant;

use jiff::Timestamp;
use ostrakon::engine;
use ostrakon::engine::Reporter;
use ostrakon::engine::Workspace;
use ostrakon_discord::capture::Sink;
use ostrakon_discord::profile::DiscordNormalizer;
use ostrakon_format::envelope::Envelope;
use ostrakon_index::Mark;
use serde_json::json;

struct Quiet;
impl Reporter for Quiet {
    fn log(&self, _: String) {}
    fn progress(&self, _: &str, _: u64, _: Option<u64>) {}
}

#[test]
#[ignore = "slow; run manually"]
fn two_hundred_thousand_messages() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::var("SCALE_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200_000);
    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::open(dir.path())?;
    let t = Instant::now();
    {
        let mut sink = ws.sink()?;
        for i in 1..=n {
            let data = json!({"id": i.to_string(), "channel_id": "7", "type": 0, "content": format!("message number {i} with some text to make it realistic"),
                "timestamp": "2026-01-01T00:00:00+00:00", "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
                "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "flags": 0, "components": [],
                "author": {"id": (i % 7).to_string(), "username": "u", "discriminator": "0", "global_name": null, "avatar": null}});
            let env = Envelope::from_value(
                &DiscordNormalizer,
                "discord.message",
                format!("discord:message:7:{i}"),
                Timestamp::now(),
                json!({}),
                &data,
            )?;
            sink.emit(env)?;
        }
        sink.checkpoint()?;
    }
    println!("staged {n} in {:?}", t.elapsed());
    let t = Instant::now();
    let ids = ws.index.message_ids(None, &Default::default())?;
    ws.index.tx(|ix| ix.set_mark(&ids, Mark::Archive, true))?;
    println!("marked in {:?}", t.elapsed());
    let t = Instant::now();
    let c = engine::commit::commit(&mut ws, "scale", &Quiet)?;
    println!("committed {} records in {:?}", c.records, t.elapsed());
    assert_eq!(c.messages, n);
    let t = Instant::now();
    ws.reindex()?;
    println!("reindexed in {:?}", t.elapsed());
    let t = Instant::now();
    #[cfg(feature = "parquet")]
    engine::export::export_parquet(&ws, &dir.path().join("x.parquet"), false)?;
    println!("parquet export in {:?}", t.elapsed());
    assert!(engine::maintenance::verify(&ws, false, &Quiet)?.is_empty());
    let size: u64 = ws
        .repo
        .bundles()?
        .iter()
        .flat_map(|b| b.manifest.segments.iter().map(|s| s.bytes))
        .sum();
    println!(
        "bundle bytes {size} ({:.1} B/message)",
        size as f64 / n as f64
    );
    Ok(())
}
