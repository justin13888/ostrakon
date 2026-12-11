//! Media references, including media inside forwarded messages.

use ostrakon_discord::capture::BlobRole;
use ostrakon_discord::capture::media_refs;
use ostrakon_discord::model::view::MessageView;
use serde_json::json;

type R = Result<(), Box<dyn std::error::Error>>;

#[test]
fn forwarded_message_media_is_referenced() -> R {
    let att = |id: &str, name: &str| {
        json!({"id": id, "filename": name, "size": 3, "url": format!("https://cdn.discordapp.com/attachments/1/{id}/{name}"),
               "proxy_url": format!("https://media.discordapp.net/attachments/1/{id}/{name}")})
    };
    let m: MessageView = serde_json::from_value(json!({
        "id": "10", "channel_id": "1", "type": 0, "content": "",
        "author": {"id": "5", "username": "me", "avatar": null},
        "attachments": [att("11", "own.png")],
        "message_reference": {"type": 1, "channel_id": "2", "message_id": "20"},
        "message_snapshots": [{"message": {
            "type": 0, "content": "", "attachments": [att("21", "forwarded.jpg")],
            "embeds": [{"type": "image", "url": "https://example.com/x.png",
                        "thumbnail": {"url": "https://example.com/x.png", "proxy_url": "https://images-ext-1.discordapp.net/external/abc/x.png"}}],
            "sticker_items": [{"id": "30", "name": "wave", "format_type": 1}]
        }}]
    }))?;
    let refs = media_refs(&m);
    let has = |role: BlobRole, needle: &str| {
        refs.iter()
            .any(|r| r.role == role && r.url.contains(needle))
    };
    assert!(has(BlobRole::Attachment, "own.png"));
    assert!(has(BlobRole::Attachment, "forwarded.jpg"));
    assert!(has(BlobRole::EmbedMedia, "images-ext-1"));
    assert!(has(BlobRole::Sticker, "/stickers/30."));
    Ok(())
}
