//! URL translation for BUAA WebVPN (d.buaa.edu.cn) and aTrust PANWEB (vpn.buaa.edu.cn).

use aes::Aes128;
use aes::cipher::KeyIvInit;
use url::Url;

use super::Net;

const WEBVPN_GATEWAY: &str = "https://d.buaa.edu.cn";
const WEBVPN_HOST: &str = "d.buaa.edu.cn";
pub const ATRUST_HOST: &str = "vpn.buaa.edu.cn";
const ATRUST_PORT: u16 = 8118;
const ATRUST_SUFFIX: &str = ".vpn.buaa.edu.cn";
const WEBVPN_KEY: &[u8; 16] = b"wrdvpnisthebest!";

type CfbEnc = cfb_mode::Encryptor<Aes128>;
type CfbDec = cfb_mode::Decryptor<Aes128>;

fn encrypt_host(host: &str) -> String {
    let mut buf = host.as_bytes().to_vec();
    CfbEnc::new(WEBVPN_KEY.into(), WEBVPN_KEY.into()).encrypt(&mut buf);
    hex::encode(WEBVPN_KEY) + &hex::encode(buf)
}

fn decrypt_host(encoded: &str) -> Option<String> {
    let mut buf = hex::decode(encoded.strip_prefix(&hex::encode(WEBVPN_KEY))?).ok()?;
    CfbDec::new(WEBVPN_KEY.into(), WEBVPN_KEY.into()).decrypt(&mut buf);
    String::from_utf8(buf).ok()
}

fn suffix(u: &Url) -> String {
    let mut out = String::new();
    if let Some(q) = u.query() {
        out += "?";
        out += q;
    }
    if let Some(f) = u.fragment() {
        out += "#";
        out += f;
    }
    out
}

fn host_of(u: &Url) -> String {
    u.host_str().unwrap_or_default().to_lowercase()
}

fn to_webvpn_url(url: &str) -> String {
    let Ok(u) = Url::parse(url) else { return url.into() };
    if host_of(&u) == WEBVPN_HOST {
        return url.into();
    }
    // `Url::port` is None for the scheme's default port.
    let protocol = match u.port() {
        None => u.scheme().to_owned(),
        Some(port) => format!("{}-{port}", u.scheme()),
    };
    format!("{WEBVPN_GATEWAY}/{protocol}/{}{}{}", encrypt_host(&host_of(&u)), u.path(), suffix(&u))
}

fn atrust_encode_host(host: &str) -> String {
    host.replace('-', "--").replace(['.', ':'], "-")
}

fn atrust_decode_host(encoded: &str) -> String {
    let mut out = String::with_capacity(encoded.len());
    let mut chars = encoded.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '-' {
            if chars.peek() == Some(&'-') {
                chars.next();
                out.push('-');
            } else {
                out.push('.');
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_atrust_mapped(u: &Url) -> bool {
    u.port() == Some(ATRUST_PORT) && host_of(u).ends_with(ATRUST_SUFFIX)
}

fn to_atrust_url(url: &str) -> String {
    let Ok(u) = Url::parse(url) else { return url.into() };
    let host = host_of(&u);
    if host == ATRUST_HOST || is_atrust_mapped(&u) {
        return url.into();
    }
    let mut encoded = atrust_encode_host(&host);
    if let Some(port) = u.port() {
        encoded += &format!("-{port}-p");
    }
    if u.scheme() == "https" {
        encoded += "-s";
    }
    format!("https://{encoded}{ATRUST_SUFFIX}:{ATRUST_PORT}{}{}", u.path(), suffix(&u))
}

fn from_atrust_url(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    if !is_atrust_mapped(&u) {
        return None;
    }
    let encoded = host_of(&u).strip_suffix(ATRUST_SUFFIX)?.to_owned();
    if encoded.is_empty() || encoded.contains('.') {
        return None;
    }
    let (mut encoded, https) = match encoded.strip_suffix("-s") {
        Some(rest) => (rest.to_owned(), true),
        None => (encoded, false),
    };
    let mut port = None;
    if let Some(rest) = encoded.strip_suffix("-p")
        && let Some((head, digits)) = rest.rsplit_once('-')
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && let Ok(value) = digits.parse::<u16>()
    {
        encoded = head.to_owned();
        port = Some(value);
    }
    let original = atrust_decode_host(&encoded);
    if original.is_empty() {
        return None;
    }
    let scheme = if https { "https" } else { "http" };
    let port = port.map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{scheme}://{original}{port}{}{}", u.path(), suffix(&u)))
}

/// Unwrap a WebVPN or aTrust PANWEB URL back to the direct upstream URL (unchanged if not proxied).
pub fn from_webvpn_url(url: &str) -> String {
    if let Some(original) = from_atrust_url(url) {
        return original;
    }
    let Ok(u) = Url::parse(url) else { return url.into() };
    if host_of(&u) != WEBVPN_HOST {
        return url.into();
    }
    let mut parts = u.path().trim_start_matches('/').splitn(3, '/');
    let (Some(proto), Some(encoded)) = (parts.next(), parts.next()) else {
        return url.into();
    };
    let rest = parts.next().map(|p| format!("/{p}")).unwrap_or_default();
    let Some(original) = decrypt_host(encoded) else { return url.into() };
    let (scheme, port) = match proto.split_once('-') {
        Some((scheme, port)) => (scheme, format!(":{port}")),
        None => (proto, String::new()),
    };
    format!("{scheme}://{original}{port}{rest}{}", suffix(&u))
}

/// True when the URL is a WebVPN or aTrust portal/login page rather than a proxied upstream.
pub fn is_vpn_gateway_url(url: &str) -> bool {
    let Ok(u) = Url::parse(url) else { return false };
    let path = u.path();
    let host = host_of(&u);
    if host == WEBVPN_HOST {
        return path == "/" || path.starts_with("/login") || path.starts_with("/wengine-vpn");
    }
    host == ATRUST_HOST
        && (path == "/" || path.starts_with("/portal") || path.starts_with("/controller/v1/public/verify"))
}

/// The aTrust PANWEB verify step of the per-subdomain handshake.
pub fn is_atrust_verify_url(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| host_of(&u) == ATRUST_HOST && u.path().starts_with("/controller/v1/public/verify"))
}

/// The aTrust portal shortcut loading page, shown when the carrier session is invalid.
pub fn looks_like_atrust_shortcut(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 12_000 || trimmed.contains("<form") {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    (lower.contains("<html") || lower.contains("<!doctype"))
        && lower.contains("shortcut")
        && (lower.contains("atrust") || lower.contains("vpn.buaa.edu.cn"))
}

pub fn route_url(url: &str, net: Net) -> String {
    match net {
        Net::Webvpn => to_webvpn_url(url),
        Net::AtrustPanweb => to_atrust_url(url),
        Net::Direct => url.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webvpn_translation() {
        assert_eq!(encrypt_host("sso.buaa.edu.cn"), "77726476706e69737468656265737421e3e44ed225256951300d8db9d6562d");
        let direct = "https://iclass.buaa.edu.cn:8347/app/x.action?a=1";
        let webvpn = route_url(direct, Net::Webvpn);
        assert_eq!(
            webvpn,
            "https://d.buaa.edu.cn/https-8347/77726476706e69737468656265737421f9f44d9d342326526b0988e29d51367ba018/app/x.action?a=1"
        );
        assert_eq!(from_webvpn_url(&webvpn), direct);
        assert!(is_vpn_gateway_url("https://d.buaa.edu.cn/login?x"));
        assert!(!is_vpn_gateway_url(&webvpn));
    }

    #[test]
    fn atrust_translation() {
        let cases = [
            ("https://sso.buaa.edu.cn/login", "https://sso-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/login"),
            (
                "https://bykc.buaa.edu.cn/sscv/cas/login",
                "https://bykc-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/sscv/cas/login",
            ),
            ("https://ygdk.buaa.edu.cn/", "https://ygdk-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/"),
            (
                "https://app.buaa.edu.cn/uc/api/oauth/index?appid=1&state=STATE",
                "https://app-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/uc/api/oauth/index?appid=1&state=STATE",
            ),
            ("https://qywx.buaa.edu.cn/", "https://qywx-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/"),
            (
                "https://iclass.buaa.edu.cn:8346/?type=jumpMyCenter",
                "https://iclass-buaa-edu-cn-8346-p-s.vpn.buaa.edu.cn:8118/?type=jumpMyCenter",
            ),
            (
                "https://iclass.buaa.edu.cn:8347/app/user/login.action",
                "https://iclass-buaa-edu-cn-8347-p-s.vpn.buaa.edu.cn:8118/app/user/login.action",
            ),
            (
                "http://iclass.buaa.edu.cn:8081/app/common/get_timestamp.action",
                "https://iclass-buaa-edu-cn-8081-p.vpn.buaa.edu.cn:8118/app/common/get_timestamp.action",
            ),
            ("http://10.212.28.38/index.php", "https://10-212-28-38.vpn.buaa.edu.cn:8118/index.php"),
        ];
        for (direct, mapped) in cases {
            assert_eq!(route_url(direct, Net::AtrustPanweb), mapped);
            assert_eq!(from_webvpn_url(mapped), direct);
        }
        assert_eq!(
            route_url("https://sso.buaa.edu.cn:443/login", Net::AtrustPanweb),
            "https://sso-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/login"
        );
        assert_eq!(
            route_url("https://vpn.buaa.edu.cn/portal/shortcut.html", Net::AtrustPanweb),
            "https://vpn.buaa.edu.cn/portal/shortcut.html"
        );
        assert!(is_vpn_gateway_url("https://vpn.buaa.edu.cn/portal/shortcut.html?err_info=x"));
        assert!(is_vpn_gateway_url("https://vpn.buaa.edu.cn/controller/v1/public/verify?t=x"));
        assert!(!is_vpn_gateway_url("https://sso-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/login"));
        assert!(looks_like_atrust_shortcut(
            "<html><title>aTrust</title><script src=/portal/shortcut.js></script></html>"
        ));
        assert!(!looks_like_atrust_shortcut("<html><form><input name=x></form></html>"));
    }

    #[test]
    fn atrust_hyphen_escape_roundtrips() {
        let direct = "https://beck-online.example:8443/a?x=1#frag";
        let mapped = route_url(direct, Net::AtrustPanweb);
        assert_eq!(mapped, "https://beck--online-example-8443-p-s.vpn.buaa.edu.cn:8118/a?x=1#frag");
        assert_eq!(from_webvpn_url(&mapped), direct);
        let direct = "https://foo-p.example/";
        let mapped = route_url(direct, Net::AtrustPanweb);
        assert_eq!(mapped, "https://foo--p-example-s.vpn.buaa.edu.cn:8118/");
        assert_eq!(from_webvpn_url(&mapped), direct);
        let direct = "https://foo-p/";
        let mapped = route_url(direct, Net::AtrustPanweb);
        assert_eq!(mapped, "https://foo--p-s.vpn.buaa.edu.cn:8118/");
        assert_eq!(from_webvpn_url(&mapped), direct);
    }

    #[test]
    fn net_serializes_as_route_name() {
        assert_eq!(serde_json::to_string(&Net::Direct).unwrap(), r#""direct""#);
        assert_eq!(serde_json::to_string(&Net::Webvpn).unwrap(), r#""webvpn""#);
        assert_eq!(serde_json::to_string(&Net::AtrustPanweb).unwrap(), r#""atrust_panweb""#);
    }
}
