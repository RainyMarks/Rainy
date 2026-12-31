//! The Windows system proxy for one address, as the Windows Host asks for it (`src/main/system-proxy.ts`).
//!
//! Reads the current user's proxy settings (manual proxy, bypass list including `<local>`, automatic detection and PAC
//! scripts) through WinHTTP. Nothing here ever changes a setting.

use std::fmt;

use crate::text::wildcard_match;

/// A validated HTTP(S) proxy ready for WinHTTP (`host:port` without scheme or embedded credentials).
#[derive(Clone, PartialEq, Eq)]
pub struct ParsedProxy {
    pub server: String,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl fmt::Debug for ParsedProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedProxy")
            .field("server", &self.server)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .finish()
    }
}

/// Mask any password embedded in a proxy URL before formatting or logging.
pub fn redact_proxy(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let has_scheme = trimmed.find("://").is_some_and(|at| trimmed[..at].chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)));
    let candidate = if has_scheme { trimmed.to_owned() } else { format!("http://{trimmed}") };
    if let Ok(mut parsed) = url::Url::parse(&candidate) {
        if parsed.password().is_some() {
            let _ = parsed.set_password(Some("***"));
            let rendered = parsed.as_str().trim_end_matches('/').replace("%2A%2A%2A", "***");
            return if has_scheme {
                rendered
            } else {
                rendered.strip_prefix("http://").unwrap_or(&rendered).to_owned()
            };
        }
        return trimmed.to_owned();
    }
    if trimmed.contains('@') { "<redacted>".to_owned() } else { trimmed.to_owned() }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = ((bytes[index + 1] as char).to_digit(16), (bytes[index + 2] as char).to_digit(16))
        {
            out.push(((hi << 4) | lo) as u8);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse a user- or environment-supplied HTTP(S) proxy (`host:port` or `http(s)://[user:pass@]host[:port]`).
/// Rejects SOCKS and non-HTTP schemes, empty hosts, invalid ports, and control characters.
pub fn parse_proxy(text: &str) -> Option<ParsedProxy> {
    let value = text.trim();
    if value.is_empty() || value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let has_scheme = value.find("://").is_some_and(|at| value[..at].chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)));
    let candidate = if has_scheme { value.to_owned() } else { format!("http://{value}") };
    let parsed = url::Url::parse(&candidate).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str().filter(|host| !host.is_empty())?;
    let port = parsed.port_or_known_default().filter(|port| *port > 0)?;
    let username = (!parsed.username().is_empty()).then(|| percent_decode(parsed.username()));
    let password = parsed.password().map(percent_decode);
    Some(ParsedProxy { server: format!("{host}:{port}"), username, password })
}

fn no_proxy_covers(entry: &str, host: &str) -> bool {
    let lower = entry.to_ascii_lowercase();
    let name = lower.trim_start_matches('*').trim_start_matches('.');
    let name = name.rsplit_once(':').filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit())).map_or(name, |(name, _)| name);
    entry == "*" || host == name || host.ends_with(&format!(".{name}"))
}

fn environment_proxy_from(url: &str, https: Option<&str>, http: Option<&str>, no_proxy: Option<&str>) -> Option<ParsedProxy> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if let Some(list) = no_proxy
        && list.split([' ', ',', '\t']).filter(|entry| !entry.is_empty()).any(|entry| no_proxy_covers(entry, &host))
    {
        return None;
    }
    let chosen = if parsed.scheme().eq_ignore_ascii_case("https") { https.or(http) } else { http.or(https) };
    chosen.and_then(parse_proxy)
}

/// The proxy configured by `HTTPS_PROXY`/`HTTP_PROXY` for `url`, honoring `NO_PROXY` (aligned with `host/src/network.rs`).
pub fn environment_proxy(url: &str) -> Option<ParsedProxy> {
    let var = |names: [&str; 2]| names.iter().find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
    let https = var(["HTTPS_PROXY", "https_proxy"]);
    let http = var(["HTTP_PROXY", "http_proxy"]);
    if https.is_none() && http.is_none() {
        return None;
    }
    let no_proxy = var(["NO_PROXY", "no_proxy"]);
    environment_proxy_from(url, https.as_deref(), http.as_deref(), no_proxy.as_deref())
}

/// The proxy for `url` from a manual setting such as `127.0.0.1:7890` or `http=a:1;https=b:2`, honoring the bypass list.
/// Returns `http(s)://host:port`, or `None` for direct. SOCKS proxies count as none, as the Host cannot use them.
pub fn manual_proxy(setting: &str, bypass: &str, url: &str) -> Option<String> {
    let (scheme, host) = split_url(url)?;
    if bypassed(bypass, &host) {
        return None;
    }
    let mut fallback = None;
    for part in setting.split([';', ' ']).map(str::trim).filter(|part| !part.is_empty()) {
        match part.split_once('=') {
            Some((kind, address)) => {
                let kind = kind.to_ascii_lowercase();
                if kind == scheme {
                    return proxy_address(address);
                }
                if kind == "http" && fallback.is_none() {
                    fallback = proxy_address(address);
                }
            }
            None => return proxy_address(part),
        }
    }
    // Chromium uses the HTTP proxy for HTTPS when only an HTTP proxy is set per scheme.
    if scheme == "https" { fallback } else { None }
}

/// The first HTTP proxy in a WinHTTP or PAC answer such as `PROXY 127.0.0.1:7890; DIRECT` or `127.0.0.1:7890`.
pub fn proxy_from_answer(answer: &str) -> Option<String> {
    for rule in answer.split(';').map(str::trim).filter(|rule| !rule.is_empty()) {
        let mut words = rule.split_whitespace();
        let first = words.next().unwrap_or_default();
        let (kind, address) = match words.next() {
            Some(address) => (first.to_ascii_uppercase(), address),
            None => ("PROXY".to_owned(), first),
        };
        match kind.as_str() {
            "DIRECT" => return None,
            "PROXY" | "HTTP" => return proxy_address(address),
            "HTTPS" => return proxy_address(address).map(|p| {
                if p.starts_with("https://") { p } else { p.replacen("http://", "https://", 1) }
            }),
            _ => {}
        }
    }
    None
}

fn proxy_address(address: &str) -> Option<String> {
    let trimmed = address.trim().trim_end_matches('/');
    let (scheme, rest) = match trimmed.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => ("http", rest),
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => ("https", rest),
        Some(_) => return None,
        None => ("http", trimmed),
    };
    let (host, port) = rest.rsplit_once(':')?;
    let host_ok = !host.is_empty()
        && (host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
            || host
                .strip_prefix('[')
                .and_then(|inner| inner.strip_suffix(']'))
                .is_some_and(|inner| !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')));
    let port_num = port.parse::<u16>().ok().filter(|&p| p > 0)?;
    host_ok.then(|| format!("{scheme}://{host}:{port_num}"))
}

fn split_url(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = if authority.starts_with('[') {
        authority.split_inclusive(']').next()?.to_owned()
    } else {
        authority.split(':').next()?.to_owned()
    };
    Some((scheme.to_ascii_lowercase(), host.to_ascii_lowercase()))
}

/// Whether `host` matches the Internet Options bypass list (`;`-separated, `*` wildcards, `<local>` for dotless names).
fn bypassed(list: &str, host: &str) -> bool {
    list.split([';', ' ', ',']).map(str::trim).filter(|entry| !entry.is_empty()).any(|entry| {
        let entry = entry.to_ascii_lowercase();
        if entry == "<local>" {
            return (!host.contains('.') && !host.contains(':')) || host == "[::1]";
        }
        let entry = entry.split_once("://").map_or(entry.as_str(), |(_, rest)| rest);
        wildcard_match(entry, host, true, false)
    })
}

/// The system proxy for `url`, or `None` for direct.
#[cfg(windows)]
pub fn system_proxy(url: &str) -> Option<String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::Networking::WinHttp::*;

    use crate::text::wide;

    const CACHE_TTL: Duration = Duration::from_secs(10);
    const MAX_CACHE: usize = 128;

    fn shared_session() -> *mut std::ffi::c_void {
        static SESSION: OnceLock<usize> = OnceLock::new();
        *SESSION.get_or_init(|| {
            let agent = wide("Rainy");
            // SAFETY: NUL-terminated user-agent string; session handle stays open for the process lifetime.
            let handle = unsafe { WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_NO_PROXY, std::ptr::null(), std::ptr::null(), 0) };
            handle as usize
        }) as *mut std::ffi::c_void
    }

    type CacheKey = (String, String, Option<String>, Option<String>, String, bool);
    type ProxyCache = Mutex<HashMap<CacheKey, (Instant, Option<String>)>>;
    static CACHE: OnceLock<ProxyCache> = OnceLock::new();

    unsafe fn take(ptr: *mut u16) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: WinHTTP returns NUL-terminated strings it allocated with GlobalAlloc.
        let text = unsafe {
            let len = (0..).take_while(|&i| *ptr.add(i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
        };
        unsafe { GlobalFree(ptr.cast()) };
        Some(text)
    }

    // SAFETY: plain WinHTTP calls; every string WinHTTP returns is freed by `take`.
    unsafe {
        let mut config: WINHTTP_CURRENT_USER_IE_PROXY_CONFIG = std::mem::zeroed();
        if WinHttpGetIEProxyConfigForCurrentUser(&mut config) == 0 {
            return None;
        }
        let auto_url = take(config.lpszAutoConfigUrl);
        let manual = take(config.lpszProxy);
        let bypass = take(config.lpszProxyBypass).unwrap_or_default();
        let auto_detect = config.fAutoDetect != 0;

        if auto_detect || auto_url.is_some() {
            let cache_key = split_url(url).map(|(s, h)| (s, h, auto_url.clone(), manual.clone(), bypass.clone(), auto_detect));
            let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Some(key) = &cache_key
                && let Ok(guard) = cache.lock()
                && let Some((at, value)) = guard.get(key)
                && at.elapsed() < CACHE_TTL
            {
                return value.clone();
            }

            let session = shared_session();
            let mut resolved_proxy: Option<Option<String>> = None;
            if !session.is_null() {
                let auto_wide = auto_url.as_deref().map(wide);
                let mut options: WINHTTP_AUTOPROXY_OPTIONS = std::mem::zeroed();
                options.fAutoLogonIfChallenged = 1;
                if let Some(auto_wide) = &auto_wide {
                    options.dwFlags = WINHTTP_AUTOPROXY_CONFIG_URL;
                    options.lpszAutoConfigUrl = auto_wide.as_ptr();
                } else {
                    options.dwFlags = WINHTTP_AUTOPROXY_AUTO_DETECT;
                    options.dwAutoDetectFlags = WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
                }
                let target = wide(url);
                let mut info: WINHTTP_PROXY_INFO = std::mem::zeroed();
                if WinHttpGetProxyForUrl(session, target.as_ptr(), &mut options, &mut info) != 0 {
                    let answer = take(info.lpszProxy);
                    let _ = take(info.lpszProxyBypass);
                    if info.dwAccessType == WINHTTP_ACCESS_TYPE_NO_PROXY {
                        resolved_proxy = Some(None);
                    } else if let Some(answer) = answer {
                        resolved_proxy = Some(proxy_from_answer(&answer));
                    }
                }
            }
            let result = match resolved_proxy {
                Some(answer) => answer,
                None => manual.as_deref().and_then(|manual| manual_proxy(manual, &bypass, url)),
            };
            if let Some(key) = cache_key
                && let Ok(mut guard) = cache.lock()
            {
                if guard.len() >= MAX_CACHE {
                    guard.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
                }
                guard.insert(key, (Instant::now(), result.clone()));
            }
            return result;
        }
        manual.and_then(|manual| manual_proxy(&manual, &bypass, url))
    }
}

#[cfg(not(windows))]
pub fn system_proxy(_url: &str) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_manual_settings() {
        assert_eq!(manual_proxy("127.0.0.1:7890", "", "https://api.deepseek.com/v1"), Some("http://127.0.0.1:7890".into()));
        assert_eq!(manual_proxy("HTTP://127.0.0.1:7890/", "", "https://api.deepseek.com/v1"), Some("http://127.0.0.1:7890".into()));
        assert_eq!(manual_proxy("HTTPS://proxy.example:8443", "", "https://api.deepseek.com/v1"), Some("https://proxy.example:8443".into()));
        assert_eq!(manual_proxy("http=a:1;https=b:2", "", "https://x.com"), Some("http://b:2".into()));
        assert_eq!(manual_proxy("http=a:1", "", "https://x.com"), Some("http://a:1".into()));
        assert_eq!(manual_proxy("socks=s:1", "", "https://x.com"), None);
        assert_eq!(manual_proxy("127.0.0.1:0", "", "https://x.com"), None);
        assert_eq!(manual_proxy("127.0.0.1:99999", "", "https://x.com"), None);
        assert_eq!(manual_proxy("[::1]:7890", "", "https://x.com"), Some("http://[::1]:7890".into()));
        assert_eq!(manual_proxy("[bad\r\n]:7890", "", "https://x.com"), None);
    }

    #[test]
    fn honors_the_bypass_list() {
        let bypass = "localhost;127.*;*.corp.example;<local>";
        assert_eq!(manual_proxy("p:1", bypass, "http://localhost:3000/"), None);
        assert_eq!(manual_proxy("p:1", bypass, "http://127.0.0.1/"), None);
        assert_eq!(manual_proxy("p:1", bypass, "http://[::1]:8080/"), None);
        assert_eq!(manual_proxy("p:1", bypass, "https://git.corp.example/x"), None);
        assert_eq!(manual_proxy("p:1", bypass, "http://intranet/"), None);
        assert_eq!(manual_proxy("p:1", bypass, "https://api.openai.com/"), Some("http://p:1".into()));
    }

    #[test]
    fn reads_pac_answers() {
        assert_eq!(proxy_from_answer("PROXY 127.0.0.1:7890; DIRECT"), Some("http://127.0.0.1:7890".into()));
        assert_eq!(proxy_from_answer("DIRECT"), None);
        assert_eq!(proxy_from_answer("SOCKS5 a:1; HTTPS b:2"), Some("https://b:2".into()));
        assert_eq!(proxy_from_answer("127.0.0.1:7890"), Some("http://127.0.0.1:7890".into()));
    }

    #[test]
    fn parses_manual_and_environment_proxies() {
        assert_eq!(
            parse_proxy("127.0.0.1:7890"),
            Some(ParsedProxy { server: "127.0.0.1:7890".into(), username: None, password: None })
        );
        let auth = parse_proxy("http://alice:p%40ss@proxy.example:8080/").unwrap();
        assert_eq!(
            auth,
            ParsedProxy { server: "proxy.example:8080".into(), username: Some("alice".into()), password: Some("p@ss".into()) }
        );
        let debug = format!("{auth:?}");
        assert!(debug.contains("***") && !debug.contains("p@ss"), "leaked password in Debug: {debug}");
        assert_eq!(redact_proxy("http://alice:secret@proxy.example:8080/"), "http://alice:***@proxy.example:8080");
        assert_eq!(redact_proxy("alice:secret@proxy.example:8080"), "alice:***@proxy.example:8080");
        assert_eq!(redact_proxy("127.0.0.1:7890"), "127.0.0.1:7890");
        assert_eq!(redact_proxy("bad://user:secret@host with space"), "<redacted>");
        assert_eq!(
            parse_proxy("https://[::1]:8443"),
            Some(ParsedProxy { server: "[::1]:8443".into(), username: None, password: None })
        );
        assert_eq!(parse_proxy("socks5://127.0.0.1:1080"), None);
        assert_eq!(parse_proxy("   "), None);
        assert_eq!(parse_proxy("127.0.0.1:7890\r\nX: 1"), None);

        assert_eq!(
            environment_proxy_from("https://github.com/a", Some("http://127.0.0.1:7890"), Some("http://127.0.0.1:8000"), Some("localhost,.corp.local")),
            Some(ParsedProxy { server: "127.0.0.1:7890".into(), username: None, password: None })
        );
        assert_eq!(
            environment_proxy_from("https://github.com/a", None, Some("127.0.0.1:8000"), Some("github.com")),
            None
        );
        assert_eq!(
            environment_proxy_from("https://release-assets.githubusercontent.com/a", Some("127.0.0.1:7890"), None, Some(".githubusercontent.com")),
            None
        );
    }
}
