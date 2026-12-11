//! The `discord-v1` platform profile (FORMAT.md §7).

use ostrakon_format::fingerprint::Normalizer;
use ostrakon_format::fingerprint::for_each_string_mut;
use serde_json::Value;

/// Profile name stored in manifests.
pub const PROFILE: &str = "discord-v1";

/// Query parameters that are signed expiry tokens on Discord CDN URLs.
const VOLATILE_PARAMS: [&str; 3] = ["ex", "is", "hm"];

/// True if `host` is a Discord CDN/media host.
pub fn is_discord_cdn_host(host: &str) -> bool {
    host == "cdn.discordapp.com"
        || host == "media.discordapp.net"
        || (host.starts_with("images-ext-") && host.ends_with(".discordapp.net"))
}

/// Strip the volatile signature params from a Discord CDN URL. Returns `None`
/// if `s` is not such a URL or has none of those params.
///
/// This is a pure string algorithm (FORMAT.md §7) so any implementation gets
/// identical bytes: no URL parsing, decoding or re-encoding.
///
/// 0. `s` contains no byte `0x00`–`0x20` or `0x7F` (whitespace or control):
///    only a bare URL is a URL, never text that starts with one.
/// 1. `s` starts with exactly `https://` or `http://`.
/// 2. The authority runs to the first `/`, `?` or `#`; ASCII-lowercased it
///    must be a Discord CDN host.
/// 3. The query is the text after the first `?` up to the first `#`.
/// 4. Split it on `&`; drop items whose name (text before the first `=`, or
///    the whole item) is exactly `ex`, `is` or `hm`.
/// 5. If nothing was dropped: `None`. Otherwise rejoin with `&`, omitting the
///    `?` if no items remain; everything else is byte-identical.
pub fn strip_volatile(s: &str) -> Option<String> {
    if s.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return None;
    }
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))?;
    let scheme_len = s.len() - rest.len();
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    if !is_discord_cdn_host(&rest[..auth_end].to_ascii_lowercase()) {
        return None;
    }
    let q = s.find('?')?;
    if q < scheme_len + auth_end {
        return None;
    }
    let frag = s[q..].find('#').map_or(s.len(), |f| q + f);
    let query = &s[q + 1..frag];
    let items: Vec<&str> = query.split('&').collect();
    let kept: Vec<&str> = items
        .iter()
        .copied()
        .filter(|item| {
            let name = item.split_once('=').map_or(*item, |(n, _)| n);
            !VOLATILE_PARAMS.contains(&name)
        })
        .collect();
    if kept.len() == items.len() {
        return None;
    }
    let mut out = String::with_capacity(s.len());
    out.push_str(&s[..q]);
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    out.push_str(&s[frag..]);
    Some(out)
}

/// Stable key for a blob URL: the URL without volatile params.
pub fn url_key(s: &str) -> String {
    strip_volatile(s).unwrap_or_else(|| s.to_owned())
}

/// The `discord-v1` fingerprint normalizer.
#[derive(Debug, Default, Clone, Copy)]
pub struct DiscordNormalizer;

impl Normalizer for DiscordNormalizer {
    fn alg(&self) -> &str {
        "jcs-sha256/discord-v1"
    }

    fn normalize(&self, _record_type: &str, value: &mut Value) {
        for_each_string_mut(value, &mut |s| {
            if let Some(stripped) = strip_volatile(s) {
                *s = stripped;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_only_signature_params_on_cdn_hosts() {
        assert_eq!(
            strip_volatile(
                "https://cdn.discordapp.com/attachments/1/2/a.png?ex=65&is=64&hm=ab12&size=4096"
            )
            .as_deref(),
            Some("https://cdn.discordapp.com/attachments/1/2/a.png?size=4096")
        );
        assert_eq!(
            strip_volatile("https://media.discordapp.net/attachments/1/2/a.png?ex=1&is=2&hm=3")
                .as_deref(),
            Some("https://media.discordapp.net/attachments/1/2/a.png")
        );
        assert_eq!(strip_volatile("https://example.com/a.png?ex=1"), None);
        // Bytes outside the dropped items are untouched: no re-encoding.
        assert_eq!(
            strip_volatile("https://CDN.discordapp.com/a%7E/b%20c.png?x=%7E~&ex=1&y=a/b:c#frag")
                .as_deref(),
            Some("https://CDN.discordapp.com/a%7E/b%20c.png?x=%7E~&y=a/b:c#frag")
        );
        assert_eq!(
            strip_volatile(
                "https://images-ext-1.discordapp.net/external/abc/https/x.png?hm=1&width=5"
            )
            .as_deref(),
            Some("https://images-ext-1.discordapp.net/external/abc/https/x.png?width=5")
        );
        assert_eq!(
            strip_volatile("https://cdn.discordapp.com/a.png?size=1"),
            None
        );
        assert_eq!(
            strip_volatile("https://cdn.discordapp.com:8443/a.png?ex=1"),
            None
        );
        assert_eq!(
            strip_volatile("HTTPS://cdn.discordapp.com/a.png?ex=1"),
            None
        );
        assert_eq!(strip_volatile("not a url"), None);
        // Text that starts with a CDN URL is text: an edit after the URL
        // must change the fingerprint.
        assert_eq!(
            strip_volatile("https://cdn.discordapp.com/a.png?ex=1 then words"),
            None
        );
        assert_eq!(
            strip_volatile("https://cdn.discordapp.com/a.png?ex=1\n"),
            None
        );
        assert_eq!(
            url_key("https://cdn.discordapp.com/x.png"),
            "https://cdn.discordapp.com/x.png"
        );
    }
}
