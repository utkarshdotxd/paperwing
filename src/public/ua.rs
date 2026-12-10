// SPDX-License-Identifier: AGPL-3.0-only

//! What a user agent says about where an email was read (spec M3d §4.1): a device class and a mail
//! client or browser. Heuristics over the string, nothing looked up, so it is only as good as
//! what mail apps admit to: Apple Mail's user agent is a WebKit one with no `Safari` token, Gmail
//! and Yahoo load images through proxies that name themselves, and a desktop Outlook says so.

/// `(device, client)`. `device` is one of `desktop`, `mobile`, `tablet`, `other`.
pub fn classify(user_agent: Option<&str>) -> (&'static str, &'static str) {
    let Some(ua) = user_agent else {
        return ("other", "Unknown");
    };
    let l = ua.to_ascii_lowercase();
    let has = |s: &str| l.contains(s);
    // Proxies and apps that name themselves come first: their strings also carry a browser's.
    let client = if has("googleimageproxy") || has("gmail") {
        "Gmail"
    } else if has("yahoomailproxy") || has("yahoo") {
        "Yahoo Mail"
    } else if has("outlook") || has("ms-office") || has("microsoft office") {
        "Outlook"
    } else if has("thunderbird") {
        "Thunderbird"
    } else if has("edg/") || has("edge/") {
        "Edge"
    } else if has("firefox/") {
        "Firefox"
    } else if has("chrome/") || has("crios/") {
        "Chrome"
    } else if has("safari/") {
        "Safari"
    } else if has("applewebkit") {
        // WebKit without a Safari token is a mail app drawing the message, which on Apple's
        // platforms is Apple Mail.
        "Apple Mail"
    } else {
        "Other"
    };
    let device = if has("ipad") || has("tablet") || (has("android") && !has("mobile")) {
        "tablet"
    } else if has("iphone") || has("ipod") || has("mobile") || has("android") {
        "mobile"
    } else if has("windows") || has("macintosh") || has("x11") || has("linux") || has("cros") {
        "desktop"
    } else {
        "other"
    };
    (device, client)
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn the_common_readers_are_told_apart() {
        for (ua, want) in [
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148",
                ("mobile", "Apple Mail"),
            ),
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 Version/17.0 Mobile/15E148 Safari/604.1",
                ("mobile", "Safari"),
            ),
            (
                "Mozilla/5.0 (Windows NT 5.1; rv:11.0) Gecko Firefox/11.0 (via ggpht.com GoogleImageProxy)",
                ("desktop", "Gmail"),
            ),
            (
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/120.0 Safari/537.36 Edg/120.0",
                ("desktop", "Edge"),
            ),
            (
                "Mozilla/5.0 (Linux; Android 13; Pixel 7) AppleWebKit/537.36 Chrome/120.0 Mobile Safari/537.36",
                ("mobile", "Chrome"),
            ),
            (
                "Mozilla/5.0 (Linux; Android 13; SM-X700) AppleWebKit/537.36 Chrome/120.0 Safari/537.36",
                ("tablet", "Chrome"),
            ),
            (
                "Mozilla/5.0 (iPad; CPU OS 17_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148",
                ("tablet", "Apple Mail"),
            ),
            (
                "Microsoft Office/16.0 (Windows NT 10.0; Microsoft Outlook 16.0)",
                ("desktop", "Outlook"),
            ),
        ] {
            assert_eq!(classify(Some(ua)), want, "{ua}");
        }
        assert_eq!(classify(None), ("other", "Unknown"));
    }
}
