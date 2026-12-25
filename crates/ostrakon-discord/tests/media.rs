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

/// Everything a message shows that Discord hosts: icons in embeds, media in
/// components, and custom emoji written in the text (also when forwarded).
#[test]
fn icons_components_and_text_emoji_are_referenced() -> R {
    let ext = |n: &str| format!("https://images-ext-1.discordapp.net/external/{n}");
    let m: MessageView = serde_json::from_value(json!({
        "id": "10", "channel_id": "1", "type": 0,
        "content": "hi <:wave:101> <a:dance:102> <@5> <:bad name:103> <:x:> <:wave:101> a < b",
        "author": {"id": "5", "username": "me", "avatar": null},
        "embeds": [{"author": {"name": "a", "icon_url": "https://example.com/a.png", "proxy_icon_url": ext("author.png")},
                    "footer": {"text": "f", "icon_url": "https://example.com/not-hosted.png"}},
                   {"footer": {"text": "f", "proxy_icon_url": ext("footer.png")}}],
        "components": [{"type": 12, "items": [{"media": {"url": "https://example.com/g.png", "proxy_url": ext("gallery.png")}}]},
                       {"type": 1, "components": [{"type": 2, "emoji": {"id": "104", "name": "btn", "animated": false}}]}],
        "message_snapshots": [{"message": {"content": "fwd <:fwd:105>"}}]
    }))?;
    let mut urls: Vec<String> = media_refs(&m).into_iter().map(|r| r.url).collect();
    urls.sort();
    let emoji = |n: &str| format!("https://cdn.discordapp.com/emojis/{n}");
    let mut want = vec![
        emoji("101.png"),
        emoji("102.gif"),
        emoji("104.png"),
        emoji("105.png"),
        ext("author.png"),
        ext("footer.png"),
        ext("gallery.png"),
    ];
    want.sort();
    assert_eq!(urls, want);
    Ok(())
}
