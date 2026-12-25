//! Format and policy logic formerly implemented by the Go host.
use base64::{
    alphabet,
    engine::{general_purpose::GeneralPurpose, GeneralPurposeConfig},
    Engine,
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    net::{IpAddr, Ipv4Addr},
    sync::OnceLock,
};
/// Characters a name may not contain, because they reorder text, have no agreed
/// appearance or are invisible. This is not every invisible character: variation
/// selectors, Hangul fillers and U+034F have always been accepted and still are.
fn hidden(c: char) -> bool {
    c.is_control()
        || c as u32 & 0xfffe == 0xfffe
        || matches!(c,
            // Format characters, including every bidirectional control.
            // `checked_chars` tests the joiners U+200C and U+200D separately.
            '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}'
            | '\u{890}'..='\u{891}' | '\u{8e2}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
            | '\u{fff0}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e00ff}' | '\u{e01f0}'..='\u{e0fff}'
            // Uncommon spaces that are thin enough to miss.
            | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}'
            // Private use and the noncharacter block.
            | '\u{e000}'..='\u{f8ff}' | '\u{fdd0}'..='\u{fdef}' | '\u{f0000}'..)
}
/// Persian and Indic spelling and many emoji need an invisible joiner. It must
/// stand between two characters that can use one: anywhere else it would make
/// two different names look the same.
fn joiner_allowed(before: Option<char>, joiner: char, after: Option<char>) -> bool {
    let (Some(before), Some(after)) = (before, after) else {
        return false;
    };
    // Blocks of the scripts that use joiners. Each Indic script has its own.
    let script = |c: char| match c as u32 {
        0x600..=0x6ff | 0x750..=0x77f | 0x870..=0x8ff => Some(0x600),
        0x700..=0x74f => Some(0x700),
        c @ 0x900..=0xdff => Some(c & !0x7f),
        _ => None,
    };
    // The Indic sign that joins consonants, at the same place in each block
    // except Sinhala.
    let virama = |c: char| script(c) >= Some(0x900) && c as u32 & 0x7f == 0x4d || c == '\u{dca}';
    let letter = |c: char| c.is_alphabetic() || virama(c);
    if script(before).is_some()
        && script(before) == script(after)
        && letter(before)
        && letter(after)
    {
        // An Indic joiner only has a meaning next to that sign.
        return script(before) < Some(0x900) || virama(before) || virama(after);
    }
    // Every emoji sequence has a pictograph or an emoji selector at the join.
    let pictograph = |c| matches!(c, '\u{1f000}'..='\u{1faff}');
    let emoji = |c| pictograph(c) || matches!(c, '\u{2190}'..='\u{2bff}');
    joiner == '\u{200d}'
        && emoji(after)
        && (before == '\u{fe0f}' || emoji(before) && (pictograph(before) || pictograph(after)))
}
/// Pairs each character with whether a name may contain it at that position.
fn checked_chars(s: &str) -> impl Iterator<Item = (char, bool)> + '_ {
    let mut before = None;
    let mut chars = s.chars().peekable();
    std::iter::from_fn(move || {
        let c = chars.next()?;
        let allowed = if matches!(c, '\u{200c}' | '\u{200d}') {
            joiner_allowed(before, c, chars.peek().copied())
        } else {
            !hidden(c)
        };
        before = Some(c);
        Some((c, allowed))
    })
}
/// Makes a name typed into another program acceptable to `security.display`.
/// The result is empty if nothing visible is left.
pub fn clean_display(s: &str, max: usize) -> String {
    let clean = |s: &str| -> String {
        let spaced: String = checked_chars(s)
            .map(|(c, allowed)| if allowed { c } else { ' ' })
            .collect();
        spaced.trim().chars().take(max).collect()
    };
    // Shortening can cut an emoji sequence after its joiner.
    clean(&clean(s))
}
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn number(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap_or(0)
}
fn boolean(v: &Value, k: &str) -> bool {
    v[k].as_bool().unwrap_or(false)
}
fn port(p: i64) -> Result<(), String> {
    if !(1..=65535).contains(&p) {
        Err(format!("port {p} is out of range (1-65535)"))
    } else {
        Ok(())
    }
}
fn display(field: &str, s: &str, max: i64, required: bool) -> Result<(), String> {
    let s = s.trim();
    if s.is_empty() {
        return if required {
            Err(format!("{field} must not be empty"))
        } else {
            Ok(())
        };
    }
    let n = s.chars().count();
    if n as i64 > max {
        return Err(format!("{field} is too long ({n} characters, max {max})"));
    }
    if let Some((c, _)) = checked_chars(s).find(|(_, allowed)| !allowed) {
        return Err(format!(
            "{field} contains a character that cannot be shown safely (U+{:04X})",
            c as u32
        ));
    }
    Ok(())
}
fn slug(s: &str) -> Result<(), String> {
    let good = !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && s.as_bytes()[0] != b'-'
        && s.as_bytes()[s.len() - 1] != b'-';
    if good {
        Ok(())
    } else {
        Err(format!(
            "{s:?} is not a valid identifier (use 1-32 lowercase letters, digits or dashes)"
        ))
    }
}
fn hostname(s: &str) -> Result<(), String> {
    if !s.is_empty()
        && s.len() <= 253
        && s.split('.').all(|p| {
            !p.is_empty()
                && p.len() <= 64
                && p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                && p.as_bytes()[0] != b'-'
                && p.as_bytes()[p.len() - 1] != b'-'
        })
    {
        Ok(())
    } else {
        Err(format!("{s:?} is not a valid host name"))
    }
}
fn ip(s: &str) -> Option<(IpAddr, &str)> {
    let (s, z) = match s.split_once('%') {
        Some((_, "")) => return None,
        Some(pair) => pair,
        None => (s, ""),
    };
    let p = s.parse::<IpAddr>().ok()?;
    if !z.is_empty() && !p.is_ipv6() {
        return None;
    }
    let p = match p {
        IpAddr::V6(v) => v.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(p),
        _ => p,
    };
    Some((p, z))
}
fn public_ip(s: &str) -> bool {
    match ip(s) {
        Some((IpAddr::V4(p), _)) => public_ipv4(p),
        Some((IpAddr::V6(p), _)) => {
            let wrapped = |high: u16, low: u16| {
                let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
                public_ipv4(Ipv4Addr::new(a, b, c, d))
            };
            match p.segments() {
                // NAT64 and 6to4 lead to the IPv4 address inside.
                [0x64, 0xff9b, 0, 0, 0, 0, high, low] => wrapped(high, low),
                [0x2002, high, low, ..] => wrapped(high, low),
                // Reserved for protocols such as Teredo.
                [0x2001, 0..=0x1ff, ..] => false,
                // Every other public address is in 2000::/3.
                [first, ..] => first & 0xe000 == 0x2000,
            }
        }
        None => false,
    }
}
/// The ranges for documentation count as public: they are used as examples of
/// public addresses, and lead nowhere.
fn public_ipv4(p: Ipv4Addr) -> bool {
    let b = p.octets();
    !(b[0] == 0
        || p.is_loopback()
        || p.is_private()
        || p.is_link_local()
        || p.is_multicast()
        || (b[0] == 100 && b[1] & 0xc0 == 64)
        || b[..3] == [192, 0, 0]
        || (b[0] == 198 && b[1] & 0xfe == 18)
        || b[0] >= 240)
}
fn destination(s: &str) -> Result<String, String> {
    let malformed =
        || format!("destination {s:?} must look like host:port (for example 127.0.0.1:25565)");
    let t = s.trim();
    let (h, p) = if let Some(t) = t.strip_prefix('[') {
        let Some((h, p)) = t.split_once(']') else {
            return Err(malformed());
        };
        let Some(p) = p.strip_prefix(':') else {
            return Err(malformed());
        };
        (h, p)
    } else {
        let Some((h, p)) = t.rsplit_once(':') else {
            return Err(malformed());
        };
        if h.contains(':') {
            return Err(malformed());
        };
        (h, p)
    };
    if p.contains([':', '[', ']']) || h.contains(['[', ']']) {
        return Err(malformed());
    }
    let h = if h.eq_ignore_ascii_case("localhost") {
        "127.0.0.1"
    } else {
        h
    };
    let Some((a, z)) = ip(h) else {
        return Err(format!(
            "destination host {h:?} must be an IP address (or localhost)"
        ));
    };
    if a.is_unspecified() || a.is_multicast() {
        return Err("destination must be a specific unicast address".into());
    }
    let n = if !p.is_empty()
        && p.strip_prefix(['+', '-'])
            .unwrap_or(p)
            .bytes()
            .all(|b| b.is_ascii_digit())
    {
        p.parse::<i64>().ok()
    } else {
        None
    };
    let Some(n) = n else {
        return Err(format!("destination port {p:?} is not a number"));
    };
    port(n)?;
    Ok(match a {
        IpAddr::V4(a) => format!("{a}:{n}"),
        IpAddr::V6(a) => {
            if z.is_empty() {
                format!("[{a}]:{n}")
            } else {
                format!("[{a}%{z}]:{n}")
            }
        }
    })
}
fn public_key(s: &str) -> Result<String, String> {
    let s = s.trim();
    let Some(rest) = s.strip_prefix("nodekey:") else {
        return Err("public key must start with \"nodekey:\"".into());
    };
    if rest.len() != 64 {
        return Err(format!(
            "public key must be 64 hex characters after \"nodekey:\" (got {})",
            rest.len()
        ));
    }
    if !rest
        .bytes()
        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("public key must be lowercase hexadecimal".into());
    }
    if rest.bytes().all(|c| c == b'0') {
        return Err("public key must not be all zeros".into());
    }
    Ok(s.into())
}
const HOST: &str = "127.0.0.1";
fn games() -> Value {
    json!([
{"type":"minecraft-java","name":"Minecraft: Java Edition","protocol":"tcp","defaultPort":25565,"verified":"protocol","hint":"In Minecraft choose Multiplayer, then Add Server, and enter the local address shown here as the server address.","launchArgs":"","launchUri":""},
{"type":"minecraft-bedrock","name":"Minecraft: Bedrock Edition","protocol":"udp","defaultPort":19132,"verified":"protocol","hint":"In Minecraft Bedrock choose Play, Servers, Add Server and enter 127.0.0.1 with the port shown here. The Windows Store edition blocks connections to the same PC by default; a one-time loopback exemption may be required (see the docs). Bedrock on consoles and phones is not supported.","launchArgs":"","launchUri":"minecraft://connect?serverUrl={host}&serverPort={port}"},
{"type":"factorio","name":"Factorio","protocol":"udp","defaultPort":34197,"verified":"protocol","hint":"In Factorio choose Multiplayer, Connect to address, and enter the local address shown here.","launchArgs":"--mp-connect {address}","launchUri":""},
{"type":"custom","name":"Other game","protocol":"","defaultPort":0,"verified":"protocol","hint":"Point your game at the local address shown here.","launchArgs":"","launchUri":""}])
}
fn check_game(g: &str, p: &str) -> Result<(), String> {
    let all = games();
    let Some(g) = all.as_array().unwrap().iter().find(|v| v["type"] == g) else {
        return Err(format!("unknown game type {g:?}"));
    };
    if p != "tcp" && p != "udp" {
        return Err(format!("unknown protocol {p:?} (use tcp or udp)"));
    }
    if g["protocol"] != "" && g["protocol"] != p {
        return Err(format!(
            "{} uses {}, not {p}",
            text(g, "name"),
            text(g, "protocol")
        ));
    }
    Ok(())
}
fn redact(v: &Value) -> String {
    let mut s = text(v, "text").to_owned();
    if let Some(secrets) = v["secrets"].as_array() {
        for secret in secrets {
            if let Some(secret) = secret.as_str().filter(|s| s.len() >= 8) {
                s = s.replace(secret, "[redacted]")
            }
        }
    }
    static TOKENS: OnceLock<Regex> = OnceLock::new();
    TOKENS
        .get_or_init(|| {
            Regex::new(
                r"(?-u:\btc[A-Za-z0-9_-]{60,})|(?:privkey|psk):[0-9a-fA-F]{16,}|glink1\.[A-Za-z0-9_-]{16,}",
            )
            .unwrap()
        })
        .replace_all(&s, "[redacted]")
        .into_owned()
}
pub fn check_invite_expiry(expires_at: &Value) -> Result<(), String> {
    if expires_at.is_null() {
        return Ok(());
    }
    let expires = expires_at
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .ok_or("invalid invitation expiry")?;
    if expires <= chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()) {
        return Err("this invitation has expired; ask the host for a fresh one".into());
    }
    Ok(())
}

/// The longest time an invitation can be limited to from an app: a year.
pub const MAX_EXPIRY_HOURS: i64 = 366 * 24;

/// When an invitation made now stops working. Null means never.
pub fn invite_expiry(hours: &Value) -> Result<Value, String> {
    if hours.is_null() {
        return Ok(Value::Null);
    }
    let hours = hours
        .as_i64()
        .filter(|hours| (1..=MAX_EXPIRY_HOURS).contains(hours))
        .ok_or("choose an invitation lifetime from one hour to a year")?;
    let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
    let expiry = now + chrono::TimeDelta::hours(hours);
    Ok(json!(
        expiry.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    ))
}

fn invite_fields(v: &Value) -> Result<(), String> {
    let b = number(v, "consoleBridge");
    if !(0..=1).contains(&b) {
        return Err("console bridge version is not supported by this GameLink".into());
    }
    if b != 0 && v["game"] != "minecraft-bedrock" {
        return Err("console bridge requires Minecraft Bedrock".into());
    }
    display("name", text(v, "name"), 64, true)?;
    display("note", text(v, "note"), 200, false)?;
    check_invite_expiry(&v["expiresAt"])?;
    check_game(text(v, "game"), text(v, "proto"))?;
    port(number(v, "port"))
}
fn b64() -> GeneralPurpose {
    GeneralPurpose::new(
        &alphabet::URL_SAFE,
        GeneralPurposeConfig::new()
            .with_encode_padding(false)
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireNone)
            .with_decode_allow_trailing_bits(true),
    )
}
// Keep duplicate fields in wire order, matching Go's struct decoder. A JSON
// map would silently reorder differently-cased duplicates before validation.
struct InviteEntries(Vec<(String, Value)>);
impl<'de> serde::Deserialize<'de> for InviteEntries {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = InviteEntries;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an invitation object")
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(InviteEntries(Vec::new()))
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                let mut fields = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    fields.push(entry)
                }
                Ok(InviteEntries(fields))
            }
        }
        d.deserialize_any(Visitor)
    }
}
// encoding/json replaces invalid UTF-8 and unpaired UTF-16 surrogates with
// U+FFFD. Preserve that behavior without weakening JSON syntax validation.
pub(crate) fn go_json(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let mut in_string = false;
    while i < b.len() {
        if b[i] == b'"' {
            in_string = !in_string;
            out.push(b[i]);
            i += 1;
            continue;
        }
        if in_string && b[i] == b'\\' && i + 1 < b.len() {
            if b[i + 1] == b'u' && i + 6 <= b.len() {
                let code = std::str::from_utf8(&b[i + 2..i + 6])
                    .ok()
                    .and_then(|s| u16::from_str_radix(s, 16).ok());
                if let Some(code) = code.filter(|c| (0xd800..=0xdfff).contains(c)) {
                    let low = if i + 12 <= b.len() && &b[i + 6..i + 8] == b"\\u" {
                        std::str::from_utf8(&b[i + 8..i + 12])
                            .ok()
                            .and_then(|s| u16::from_str_radix(s, 16).ok())
                    } else {
                        None
                    };
                    if code <= 0xdbff && low.is_some_and(|l| (0xdc00..=0xdfff).contains(&l)) {
                        out.extend_from_slice(&b[i..i + 12]);
                        i += 12;
                    } else {
                        out.extend_from_slice(b"\\ufffd");
                        i += 6;
                    }
                    continue;
                }
            }
            out.extend_from_slice(&b[i..i + 2]);
            i += 2;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).expect("JSON normalization retains UTF-8")
}
fn decode_invite(s: &str) -> Result<Value, String> {
    let s: String = s
        .chars()
        .filter(|c| !matches!(c, ' ' | '\n' | '\r' | '\t'))
        .collect();
    if s.is_empty() {
        return Err("paste an invitation first".into());
    }
    if s.len() > 8192 {
        return Err("invitation is too long to be valid".into());
    }
    let Some(body) = s.strip_prefix("glink1.") else {
        return Err(
            "this does not look like a GameLink invitation (it should start with \"glink1.\")"
                .into(),
        );
    };
    let bytes = b64().decode(body.trim_end_matches('=')).map_err(|_| {
        "invitation is damaged (could not decode it); ask for a fresh copy".to_owned()
    })?;
    let damaged = || "invitation is damaged or from an incompatible version".to_owned();
    let normalized = go_json(&bytes);
    let mut stream = serde_json::Deserializer::from_str(&normalized).into_iter::<InviteEntries>();
    let raw = stream.next().ok_or_else(damaged)?.map_err(|_| damaged())?;
    let tail = &normalized.as_bytes()[stream.byte_offset()..];
    if !tail
        .iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        return Err("invitation has unexpected trailing data".into());
    }
    let mut v = json!({"v":0,"name":"","game":"","proto":"","port":0,"addr":""});
    {
        for (k, x) in raw.0 {
            let key = match k.to_ascii_lowercase().as_str() {
                "v" => "v",
                "name" => "name",
                "game" => "game",
                "proto" => "proto",
                "port" => "port",
                "addr" => "addr",
                "note" => "note",
                "consolebridge" => "consoleBridge",
                "expiresat" => "expiresAt",
                _ => return Err(damaged()),
            };
            if x.is_null() {
                continue;
            }
            if matches!(key, "v" | "consoleBridge" | "port") {
                let n = x.as_i64().ok_or_else(damaged)?;
                if key == "port" && !(0..=65535).contains(&n) {
                    return Err(damaged());
                }
            } else if !x.is_string() {
                return Err(damaged());
            }
            if key == "expiresAt"
                && chrono::DateTime::parse_from_rfc3339(x.as_str().unwrap()).is_err()
            {
                return Err("invalid invitation expiry".into());
            }
            v[key] = x.clone();
        }
    }
    if number(&v, "v") != 1 {
        return Err(format!(
            "invitation version {} is not supported by this GameLink",
            number(&v, "v")
        ));
    }
    invite_fields(&v)?;
    Ok(v)
}
// GameLink 0.2.0 refuses to import a name with these characters, and friends do
// not update at the same time as the host. Send the closest text it accepts.
fn portable_text(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '\u{200c}' | '\u{200d}'))
        .map(|c| match c {
            '\u{a0}' | '\u{3000}' => ' ',
            c => c,
        })
        .collect()
}
fn encode_invite(v: &Value) -> String {
    let mut fields = Vec::new();
    for k in [
        "v",
        "name",
        "game",
        "proto",
        "port",
        "addr",
        "note",
        "consoleBridge",
        "expiresAt",
    ] {
        if k == "note" && text(v, k).is_empty()
            || k == "consoleBridge" && number(v, k) == 0
            || k == "expiresAt" && v[k].is_null()
        {
            continue;
        }
        let value = match k {
            "v" => json!(1),
            "name" | "note" => json!(portable_text(text(v, k))),
            _ => v[k].clone(),
        };
        fields.push(format!("\"{k}\":{value}"));
    }
    let raw = format!("{{{}}}", fields.join(","))
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!("glink1.{}", b64().encode(raw))
}
fn relay(v: &Value) -> Result<Value, String> {
    if !boolean(v, "serverKeyPresent") {
        return Err("the server address has no server key".into());
    }
    if !boolean(v, "presharedKeyPresent") {
        return Err("this address has no pre-shared key, which GameLink requires; generate the invitation with gamelink-agent".into());
    }
    let regions = v["regions"].as_array().filter(|r| r.len() == 1);
    let reg = regions.and_then(|r| r.first()).filter(|r| !r.is_null());
    let nodes = reg
        .and_then(|r| r["Nodes"].as_array())
        .filter(|r| !r.is_empty())
        .ok_or(
            "the address must include relay details; generate the invitation with gamelink-agent",
        )?;
    if nodes.len() > 8 {
        return Err("the address lists too many relay nodes".into());
    }
    let mut hosts = Vec::new();
    let mut default = true;
    for n in nodes {
        if n.is_null() {
            return Err("the address has a malformed relay entry".into());
        }
        let host = text(n, "HostName");
        hostname(host).map_err(|e| format!("relay host: {e}"))?;
        let cert = text(n, "CertName");
        if !cert.is_empty() && !cert.starts_with("sha256-raw:") {
            hostname(cert).map_err(|e| format!("relay certificate name: {e}"))?
        }
        let p = number(n, "DERPPort");
        if !(0..=65535).contains(&p) {
            return Err("relay port is out of range".into());
        }
        if !boolean(v, "allowLocalRelay") {
            if boolean(n, "InsecureForTests") {
                return Err(
                    "the address asks for an insecure relay connection and was rejected".into(),
                );
            }
            if p != 0 && p != 443 {
                return Err("the address uses a non-standard relay port and was rejected".into());
            }
            for s in [text(n, "IPv4"), text(n, "IPv6")] {
                if !s.is_empty() && s != "none" && !public_ip(s) {
                    return Err(
                        "the address points the relay at a private or invalid IP and was rejected"
                            .into(),
                    );
                }
            }
            if ip(host).is_some() && !public_ip(host) {
                return Err("the address names a private relay IP and was rejected".into());
            }
        }
        if !hosts.contains(&host) {
            hosts.push(host)
        }
        if ![".tailcat.dev", ".ipn.dev", ".tailscale.com"]
            .iter()
            .any(|s| host.ends_with(s))
        {
            default = false
        }
    }
    Ok(
        json!({"relayHosts":hosts,"relayRegion":text(reg.unwrap(),"RegionName"),"serverKey":text(v,"serverKey").chars().take(16).collect::<String>(),"defaultRelay":default}),
    )
}
/// Dispatch a pure control-plane operation. Domain errors preserve the Go API text.
pub fn dispatch(method: &str, v: Value) -> Result<Value, String> {
    match method {
        "security.port" => {
            if !boolean(&v, "optional") || number(&v, "port") != 0 {
                port(number(&v, "port"))?
            }
            Ok(Value::Null)
        }
        "security.slug" => {
            slug(text(&v, "text"))?;
            Ok(Value::Null)
        }
        "security.hostname" => {
            hostname(text(&v, "text"))?;
            Ok(Value::Null)
        }
        "security.display" => {
            display(
                text(&v, "field"),
                text(&v, "text"),
                number(&v, "maxRunes"),
                boolean(&v, "required"),
            )?;
            Ok(Value::Null)
        }
        "security.destination" => Ok(json!(destination(text(&v, "text"))?)),
        "security.public_ip" => Ok(json!(public_ip(text(&v, "text")))),
        "identity.public_key" => Ok(json!(public_key(text(&v, "text"))?)),
        "games.all" => Ok(games()),
        "games.valid_protocol" => Ok(json!(matches!(text(&v, "proto"), "tcp" | "udp"))),
        "games.check" => {
            check_game(text(&v, "game"), text(&v, "proto"))?;
            Ok(Value::Null)
        }
        "games.expand" => Ok(json!(text(&v, "text")
            .replace("{host}", HOST)
            .replace("{port}", &number(&v, "port").to_string())
            .replace("{address}", &format!("{HOST}:{}", number(&v, "port"))))),
        "games.placeholder" => Ok(json!(["{host}", "{port}", "{address}"]
            .iter()
            .any(|p| text(&v, "text").contains(p)))),
        "security.redact" => Ok(json!(redact(&v))),
        "security.redact_add" => Ok(json!(v["secrets"]
            .as_array()
            .map(|a| a
                .iter()
                .filter(|s| s.as_str().is_some_and(|s| s.len() >= 8))
                .cloned()
                .collect::<Vec<_>>())
            .unwrap_or_default())),
        "invite.decode" => decode_invite(text(&v, "text")),
        "invite.encode" => Ok(json!(encode_invite(&v))),
        "invite.fields" => {
            invite_fields(&v)?;
            Ok(Value::Null)
        }
        "invite.address_format" => {
            let s = text(&v, "text").trim();
            if s.is_empty() {
                return Err("the server address is empty".into());
            }
            if s.len() > 2048
                || !s.starts_with("tc")
                || s.len() == 2
                || !s[2..]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
            {
                return Err("the server address is not a valid Tailcat address".into());
            }
            Ok(json!(s))
        }
        "invite.relay" => relay(&v),
        _ => Err("unknown pure method".into()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> Result<Value, String> {
        dispatch(
            "security.display",
            json!({"field":"name","text":text,"maxRunes":10,"required":true}),
        )
    }

    #[test]
    fn invitation_lifetimes_are_bounded_and_count_from_now() {
        assert_eq!(invite_expiry(&Value::Null), Ok(Value::Null));
        let day = invite_expiry(&json!(24)).unwrap();
        let ends = chrono::DateTime::parse_from_rfc3339(day.as_str().unwrap()).unwrap();
        let left = ends.to_utc() - chrono::DateTime::from(std::time::SystemTime::now());
        assert!((23 * 60 + 58..=24 * 60).contains(&left.num_minutes()));
        assert_eq!(check_invite_expiry(&day), Ok(()));
        for bad in [
            json!(0),
            json!(-1),
            json!(8785),
            json!(1.5),
            json!("24"),
            json!(true),
        ] {
            assert!(invite_expiry(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_in_any_script_are_accepted() {
        for text in [
            "ok name",
            "می\u{200c}شود",
            "マイ\u{3000}ワールド",
            "🏴\u{200d}\u{2620}\u{fe0f} SMP",
            "👩🏽\u{200d}💻",
            "\u{2764}\u{fe0f}\u{200d}🔥",
            "क\u{94d}\u{200d}ष",
            "র\u{200d}\u{9cd}যাব",
            "ශ\u{dca}\u{200d}ර\u{dd3}",
            "کار\u{200c}ها",
            "\u{26f9}\u{fe0f}\u{200d}\u{2642}\u{fe0f}",
            "a\u{a0}b",
            "\u{a0}hi\u{85}",
            "é".repeat(10).as_str(),
            "\u{34f}",
        ] {
            assert_eq!(name(text), Ok(Value::Null), "{text:?}");
            assert_eq!(clean_display(text, 10), text.trim(), "{text:?}");
        }
    }

    #[test]
    fn names_that_could_disguise_text_are_rejected() {
        for (text, code) in [
            ("tab\there", "U+0009"),
            ("bad\0name", "U+0000"),
            ("a\u{85}b", "U+0085"),
            ("x\u{202e}y", "U+202E"),
            ("a\u{2069}b", "U+2069"),
            ("a\u{200e}b", "U+200E"),
            ("a\u{200f}b", "U+200F"),
            ("a\u{61c}b", "U+061C"),
            ("a\u{2028}b", "U+2028"),
            ("a\u{2029}b", "U+2029"),
            ("a\u{200b}b", "U+200B"),
            ("a\u{2060}b", "U+2060"),
            ("a\u{ad}b", "U+00AD"),
            ("a\u{200a}b", "U+200A"),
            ("\u{feff}", "U+FEFF"),
            ("a\u{e0041}", "U+E0041"),
            ("\u{e000}", "U+E000"),
            ("\u{fdd0}", "U+FDD0"),
            ("\u{1ffff}", "U+1FFFF"),
            ("\u{10fffd}", "U+10FFFD"),
            // Joiners that change nothing a reader can see.
            ("S\u{200c}am", "U+200C"),
            ("S\u{200d}am", "U+200D"),
            ("\u{200d}", "U+200D"),
            ("🏴\u{200d}", "U+200D"),
            ("🏴\u{200c}\u{2620}", "U+200C"),
            ("می\u{200c}\u{200c}شود", "U+200C"),
            ("علی\u{200c}", "U+200C"),
            ("علی\u{200c} a", "U+200C"),
            ("علی\u{200c}a", "U+200C"),
            ("علی\u{200c}،", "U+200C"),
            ("علی\u{200c}क", "U+200C"),
            ("ก\u{200c}ข", "U+200C"),
            ("က\u{200d}ခ", "U+200D"),
            ("क\u{200d}ष", "U+200D"),
            ("क\u{94d}\u{200d}", "U+200D"),
            ("क\u{94d}\u{200d}ষ", "U+200D"),
            ("\u{2605}\u{200d}\u{2605}", "U+200D"),
        ] {
            let error = name(text).unwrap_err();
            assert!(error.ends_with(&format!("safely ({code})")), "{error}");
            let clean = clean_display(text, 10);
            assert!(clean.is_empty() || name(&clean).is_ok(), "{clean:?}");
        }
        for text in ["", "  ", "\u{3000}"] {
            assert_eq!(name(text).unwrap_err(), "name must not be empty");
        }
        assert!(name(&"é".repeat(11)).unwrap_err().contains("too long"));
        assert_eq!(clean_display(" a\tb\u{202e} ", 10), "a b");
        assert_eq!(clean_display("ab🏴\u{200d}\u{2620}", 4), "ab🏴");
    }

    #[test]
    fn invitations_keep_names_importable_by_older_versions() {
        let invite = json!({"v":1,"name":"マイ\u{3000}ワールド","note":"می\u{200c}شود a\u{a0}b",
            "game":"factorio","proto":"udp","port":34197,"addr":"tc"});
        let decoded = dispatch(
            "invite.decode",
            json!({"text":dispatch("invite.encode", invite).unwrap()}),
        )
        .unwrap();
        assert_eq!(decoded["name"], "マイ ワールド");
        assert_eq!(decoded["note"], "میشود a b");
    }

    #[test]
    fn redaction_covers_invitations_and_unregistered_pre_shared_keys() {
        let invite = dispatch(
            "invite.encode",
            json!({"v":1,"name":"Game","game":"factorio","proto":"udp","port":34197,"addr":"tc"}),
        )
        .unwrap();
        let psk = format!("psk:{}", "0f".repeat(32));
        for secret in [invite.as_str().unwrap(), &psk] {
            for (text, expected) in [
                (secret.to_owned(), "[redacted]"),
                (
                    format!("cannot parse {secret:?}: bad"),
                    "cannot parse \"[redacted]\": bad",
                ),
            ] {
                assert_eq!(
                    dispatch("security.redact", json!({"text":text,"secrets":[]})).unwrap(),
                    expected
                );
            }
        }
    }

    // Error messages repeat what was typed, so hidden text must show as escapes.
    #[test]
    fn quoted_input_shows_hidden_characters() {
        for c in ('\0'..=char::MAX).filter(|&c| hidden(c)) {
            let error = slug(&format!("a{c}b")).unwrap_err();
            assert!(!error.contains(c), "U+{:04X} is not visible", c as u32);
        }
    }

    #[test]
    fn only_globally_reachable_addresses_are_public() {
        for (text, public) in [
            ("8.8.8.8", true),
            ("192.0.1.1", true),
            ("198.17.255.255", true),
            ("198.20.0.1", true),
            ("223.255.255.1", true),
            ("0.1.2.3", false),
            ("192.0.0.8", false),
            ("198.18.0.1", false),
            ("198.19.255.255", false),
            ("240.0.0.1", false),
            ("255.255.255.255", false),
            ("::ffff:198.18.0.1", false),
            ("2001:4860:4860::8888", true),
            ("2606:4700::1", true),
            // On networks without IPv4, public servers have such an address.
            ("64:ff9b::808:808", true),
            ("64:ff9b::7f00:1", false),
            ("64:ff9b::c0a8:101", false),
            ("64:ff9b::a9fe:a9fe", false),
            ("64:ff9b:1::808:808", false),
            ("2002:808:808::1", true),
            ("2002:a00:1::1", false),
            ("2002:c0a8:101::1", false),
            ("2001::1", false),
            ("::808:808", false),
            ("100::1", false),
            ("fec0::1", false),
        ] {
            assert_eq!(public_ip(text), public, "{text}");
        }
    }

    #[test]
    fn go_fixtures() {
        let cases: Value =
            serde_json::from_str(include_str!("../../../fixtures/pure.json")).unwrap();
        for c in cases.as_array().unwrap() {
            // Go counted these two as public. They are tested above.
            let address = text(&c["input"], "text");
            if c["method"] == "security.public_ip"
                && matches!(address, "255.255.255.255" | "0.1.2.3")
            {
                continue;
            }
            let got = dispatch(c["method"].as_str().unwrap(), c["input"].clone());
            if c["error"] != "" {
                assert_eq!(got.unwrap_err(), c["error"], "{c}")
            } else {
                assert_eq!(got.unwrap(), c["value"], "{c}")
            }
        }
    }
}
