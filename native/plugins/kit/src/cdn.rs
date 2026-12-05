//! Links to the images Discord keeps on its CDN: avatars, banners and
//! server icons, from the hashes Discord gives for them.

use serde_json::Value;

const CDN: &str = "https://cdn.discordapp.com";

/// An image hash as Discord gives one: letters, digits and `_`, `a_` first
/// for an animated image.
pub fn hash(value: &Value) -> Option<&str> {
    let hash = value.as_str()?;
    (!hash.is_empty() && hash.len() <= 64 && hash.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')).then_some(hash)
}

/// `gif` for an animated image, else `png`; `still` asks for `png` always.
fn extension(hash: &str, still: bool) -> &'static str {
    if hash.starts_with("a_") && !still { "gif" } else { "png" }
}

/// A user's avatar at `size` pixels, or Discord's default one for them
/// when `avatar` is `None`. `discriminator` is the old four-digit tag,
/// `"0"` or `None` for a user who has none.
pub fn avatar(user: u64, avatar: Option<&str>, discriminator: Option<&str>, size: u32, still: bool) -> String {
    match avatar {
        Some(hash) => format!("{CDN}/avatars/{user}/{hash}.{}?size={size}", extension(hash, still)),
        None => {
            // Users with a tag of their own have one of five, by tag.
            let index = match discriminator.and_then(|tag| tag.parse::<u64>().ok()) {
                Some(tag) if tag != 0 => tag % 5,
                _ => (user >> 22) % 6,
            };
            format!("{CDN}/embed/avatars/{index}.png")
        }
    }
}

/// A user's profile banner at `size` pixels.
pub fn banner(user: u64, hash: &str, size: u32, still: bool) -> String {
    format!("{CDN}/banners/{user}/{hash}.{}?size={size}", extension(hash, still))
}

/// A server's icon at `size` pixels.
pub fn guild_icon(guild: u64, hash: &str, size: u32, still: bool) -> String {
    format!("{CDN}/icons/{guild}/{hash}.{}?size={size}", extension(hash, still))
}

/// A server's banner at `size` pixels.
pub fn guild_banner(guild: u64, hash: &str, size: u32, still: bool) -> String {
    format!("{CDN}/banners/{guild}/{hash}.{}?size={size}", extension(hash, still))
}

/// The avatar and banner hashes a profile, as Discord sends it, gives its
/// user, and their old tag: `(avatar, banner, discriminator)`.
pub fn profile_images(profile: &Value) -> (Option<&str>, Option<&str>, Option<&str>) {
    let user = &profile["user"];
    let banner = hash(&profile["user_profile"]["banner"]).or_else(|| hash(&user["banner"]));
    (hash(&user["avatar"]), banner, user["discriminator"].as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_name_the_image_and_its_size() {
        assert_eq!(avatar(80, Some("abc"), None, 4096, false), "https://cdn.discordapp.com/avatars/80/abc.png?size=4096");
        assert_eq!(avatar(80, Some("a_abc"), None, 1024, false), "https://cdn.discordapp.com/avatars/80/a_abc.gif?size=1024");
        assert_eq!(avatar(80, Some("a_abc"), None, 1024, true), "https://cdn.discordapp.com/avatars/80/a_abc.png?size=1024");
        assert_eq!(banner(80, "a_b", 4096, false), "https://cdn.discordapp.com/banners/80/a_b.gif?size=4096");
        assert_eq!(guild_icon(9, "c", 512, false), "https://cdn.discordapp.com/icons/9/c.png?size=512");
        assert_eq!(guild_banner(9, "d", 512, false), "https://cdn.discordapp.com/banners/9/d.png?size=512");
    }

    #[test]
    fn default_avatars_follow_discord() {
        // (id >> 22) % 6 for users without a tag.
        assert_eq!(avatar(175_928_847_299_117_063, None, Some("0"), 4096, false), "https://cdn.discordapp.com/embed/avatars/2.png");
        assert_eq!(avatar(1 << 22, None, None, 4096, false), "https://cdn.discordapp.com/embed/avatars/1.png");
        assert_eq!(avatar(1, None, Some("0007"), 4096, false), "https://cdn.discordapp.com/embed/avatars/2.png");
    }

    #[test]
    fn hashes_are_checked_and_read_from_a_profile() {
        assert_eq!(hash(&Value::from("../x")), None);
        assert_eq!(hash(&Value::Null), None);
        let profile = serde_json::json!({"user": {"id": "1", "avatar": "aa", "banner": "bb", "discriminator": "0"},
            "user_profile": {"banner": null}});
        assert_eq!(profile_images(&profile), (Some("aa"), Some("bb"), Some("0")));
    }
}
