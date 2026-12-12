//! URL translation for BUAA WebVPN (d.buaa.edu.cn) and Sangfor WebVPN (vpn.buaa.edu.cn).

use std::sync::LazyLock;

use aes::Aes128;
use aes::cipher::KeyIvInit;
use regex::Regex;
use url::Url;

use super::Net;

pub const WEBVPN_GATEWAY: &str = "https://d.buaa.edu.cn";
pub const WEBVPN_HOST: &str = "d.buaa.edu.cn";
const WEBVPN_KEY: &[u8; 16] = b"wrdvpnisthebest!";
pub const SANGFOR_VPN_GATEWAY: &str = "https://vpn.buaa.edu.cn";
pub const SANGFOR_VPN_HOST: &str = "vpn.buaa.edu.cn";
const SANGFOR_VPN_SUFFIX: &str = ".vpn.buaa.edu.cn";

static SANGFOR_WEB_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/(?:safeurl/)?web/\d+/(https?)/\d+/([^/?#]+)(.*)$").unwrap());
static SANGFOR_PORT_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.*)-(\d+)-p$").unwrap());

type CfbEnc = cfb_mode::Encryptor<Aes128>;
type CfbDec = cfb_mode::Decryptor<Aes128>;

pub fn encrypt_host(host: &str) -> String {
    let mut buf = host.as_bytes().to_vec();
    CfbEnc::new(WEBVPN_KEY.into(), WEBVPN_KEY.into()).encrypt(&mut buf);
    hex::encode(WEBVPN_KEY) + &hex::encode(buf)
}

pub fn decrypt_host(encoded: &str) -> Option<String> {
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

fn to_sangfor_url(url: &str) -> String {
    let Ok(u) = Url::parse(url) else { return url.into() };
    let host = host_of(&u);
    if host == SANGFOR_VPN_HOST || host.ends_with(SANGFOR_VPN_SUFFIX) {
        return url.into();
    }
    let mut encoded = host.replace('-', "--").replace('.', "-");
    if let Some(port) = u.port() {
        encoded += &format!("-{port}-p");
    }
    if u.scheme() == "https" {
        encoded += "-s";
    }
    format!("https://{encoded}{SANGFOR_VPN_SUFFIX}{}{}", u.path(), suffix(&u))
}

fn from_sangfor_url(u: &Url, url: &str) -> String {
    let host = host_of(u);
    if host == SANGFOR_VPN_HOST {
        return match SANGFOR_WEB_PATH.captures(u.path()) {
            Some(m) => format!("{}://{}{}{}", m[1].to_lowercase(), &m[2], &m[3], suffix(u)),
            None => url.into(),
        };
    }
    let mut label = host.strip_suffix(SANGFOR_VPN_SUFFIX).unwrap_or(&host).to_owned();
    let scheme = match label.strip_suffix("-s") {
        Some(rest) => {
            label = rest.into();
            "https"
        }
        None => "http",
    };
    let mut port = String::new();
    if let Some(m) = SANGFOR_PORT_SUFFIX.captures(&label.clone()) {
        label = m[1].into();
        port = format!(":{}", &m[2]);
    }
    // "--" encodes "-", a single "-" encodes ".".
    let mut original = String::new();
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '-' {
            original.push(c);
        } else if chars.peek() == Some(&'-') {
            chars.next();
            original.push('-');
        } else {
            original.push('.');
        }
    }
    format!("{scheme}://{original}{port}{}{}", u.path(), suffix(u))
}

/// Unwrap a WebVPN URL back to the direct upstream URL (unchanged if not proxied).
pub fn from_webvpn_url(url: &str) -> String {
    let Ok(u) = Url::parse(url) else { return url.into() };
    let host = host_of(&u);
    if host == SANGFOR_VPN_HOST || host.ends_with(SANGFOR_VPN_SUFFIX) {
        return from_sangfor_url(&u, url);
    }
    if host != WEBVPN_HOST {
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

/// True when the URL is a WebVPN login/portal page rather than a proxied upstream.
pub fn is_vpn_gateway_url(url: &str) -> bool {
    let Ok(u) = Url::parse(url) else { return false };
    let path = u.path();
    match host_of(&u).as_str() {
        SANGFOR_VPN_HOST => !SANGFOR_WEB_PATH.is_match(path),
        WEBVPN_HOST => path == "/" || path.starts_with("/login") || path.starts_with("/wengine-vpn"),
        _ => false,
    }
}

pub fn route_url(url: &str, net: Net) -> String {
    match net {
        Net::Webvpn => to_webvpn_url(url),
        Net::VpnBuaa => to_sangfor_url(url),
        Net::Direct => url.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectors produced by the previous Python implementation.
    #[test]
    fn webvpn_translation_matches_reference() {
        assert_eq!(encrypt_host("sso.buaa.edu.cn"), "77726476706e69737468656265737421e3e44ed225256951300d8db9d6562d");
        let direct = "https://iclass.buaa.edu.cn:8347/app/x.action?a=1";
        let webvpn = route_url(direct, Net::Webvpn);
        assert_eq!(
            webvpn,
            "https://d.buaa.edu.cn/https-8347/77726476706e69737468656265737421f9f44d9d342326526b0988e29d51367ba018/app/x.action?a=1"
        );
        assert_eq!(from_webvpn_url(&webvpn), direct);
        let sangfor = route_url(direct, Net::VpnBuaa);
        assert_eq!(sangfor, "https://iclass-buaa-edu-cn-8347-p-s.vpn.buaa.edu.cn/app/x.action?a=1");
        assert_eq!(from_webvpn_url(&sangfor), direct);
        assert_eq!(
            from_webvpn_url("https://vpn.buaa.edu.cn/web/1/https/0/my--host.buaa.edu.cn/p?q=1"),
            "https://my--host.buaa.edu.cn/p?q=1"
        );
        assert!(is_vpn_gateway_url("https://d.buaa.edu.cn/login?x"));
        assert!(!is_vpn_gateway_url(&webvpn));
    }
}
