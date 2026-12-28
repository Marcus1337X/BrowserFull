//! Transform copies at the tool boundary. Network traffic and browser state stay native.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use regex_lite::Regex;
use std::sync::LazyLock;

type Check<'a> = dyn Fn(&str) -> Result<()> + 'a;
struct Mapper<'a> {
    c: &'a Connection,
    id: i64,
    check: Option<&'a Check<'a>>,
}

pub(in crate::lite) fn outbound(c: &Connection, id: i64, v: &mut Value) -> Result<()> {
    Mapper { c, id, check: None }.visit(v, "", "https", 0)
}

pub(super) fn entry_url(c: &Connection, id: i64, target: &str) -> Result<String> {
    Mapper { c, id, check: None }.string("url", target, "https", 0)
}

pub(super) fn inbound(
    c: &Connection,
    id: i64,
    v: &mut Value,
    check: impl Fn(&str) -> Result<()>,
) -> Result<()> {
    Mapper {
        c,
        id,
        check: Some(&check),
    }
    .visit(v, "", "https", 0)
}

fn is_alias(s: &str) -> bool {
    let Some(label) = s
        .strip_suffix(".invalid")
        .and_then(|s| s.rsplit('.').next())
    else {
        return false;
    };
    label.len() == 17 && label.starts_with('v') && label[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_domain(s: &str) -> bool {
    let Some((_, suffix)) = s.rsplit_once('.') else {
        return false;
    };
    suffix.len() >= 2
        && (psl::suffix(s.as_bytes()).is_some_and(|v| v.is_known())
            || matches!(
                suffix,
                "example"
                    | "test"
                    | "internal"
                    | "intra"
                    | "intranet"
                    | "local"
                    | "localhost"
                    | "lan"
                    | "corp"
                    | "invalid"
            )
            || suffix.starts_with("xn--"))
}

impl Mapper<'_> {
    // The registrable parent gets its own alias. Children share the parent
    // suffix without exposing real labels. A leading cookie dot is significant.
    fn domain(&self, raw: &str) -> Result<String> {
        let dot = if raw.starts_with('.') { "." } else { "" };
        let bare = raw.trim_start_matches('.');
        let Ok(url::Host::Domain(name)) = url::Host::parse(bare) else {
            return Ok(raw.into());
        };
        if name.is_empty() {
            return Ok(raw.into());
        }
        if let Some(check) = self.check {
            if !is_alias(&name) {
                return Ok(raw.into());
            }
            let real: String = self
                .c
                .query_row(
                    "SELECT domain FROM virtual_domains WHERE env IN (0,?) AND alias=? ORDER BY env LIMIT 1",
                    params![self.id, name],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or("虚拟域名不存在或不属于当前环境")?;
            if !matches!(url::Host::parse(&real),Ok(url::Host::Domain(ref d)) if d==&real)
                || is_alias(&real)
            {
                return Err("域名映射数据无效".into());
            }
            check(&format!("https://{real}"))?;
            return Ok(format!("{dot}{real}"));
        }
        if is_alias(&name) {
            return Ok(raw.into());
        }
        if let Some(alias) = self
            .c
            .query_row(
                "SELECT alias FROM virtual_domains WHERE env IN (0,?) AND domain=? ORDER BY env LIMIT 1",
                params![self.id, name],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            if !is_alias(&alias) {
                return Err("域名映射数据无效".into());
            }
            return Ok(format!("{dot}{alias}"));
        }
        let parent = match (psl::domain_str(&name), name.split_once('.')) {
            (Some(root), Some((_, parent))) if root != name => self.domain(parent)?,
            _ => "invalid".into(),
        };
        let token = uuid::Uuid::new_v4().simple().to_string();
        let alias = format!("v{}.{parent}", &token[..16]);
        self.c.execute(
            "INSERT INTO virtual_domains VALUES(?,?,?)",
            params![self.id, name, alias],
        )?;
        Ok(format!("{dot}{alias}"))
    }

    fn address(&self, raw: &str, scheme: &str) -> Result<String> {
        let relative = raw.starts_with("//");
        let full = if relative {
            format!("{scheme}:{raw}")
        } else {
            raw.into()
        };
        if let Some(check) = self.check {
            let normalized = if relative {
                format!("http:{raw}")
            } else {
                full
            };
            let Some(real) = restore(self.c, self.id, &normalized)? else {
                return Ok(raw.into());
            };
            check(&real)?;
            return Ok(if relative {
                real[real.find(':').unwrap() + 1..].to_owned()
            } else {
                real
            });
        }
        let Ok(url) = Url::parse(&full) else {
            return Ok(raw.into());
        };
        if !matches!(url.scheme(), "https" | "http" | "wss" | "ws")
            || url.host_str() == Some("127.0.0.1")
        {
            return Ok(raw.into());
        }
        let (origin, suffix) = parse(&full)?;
        let port = allocate(self.c, self.id, &origin)?;
        // Register private DNS names as soon as an origin is observed, so
        // subsequent bare names need only an indexed alias lookup.
        if let Some(url::Host::Domain(host)) = url.host() {
            if !is_domain(host) {
                self.domain(host)?;
            }
        }
        if relative {
            Ok(format!("//127.0.0.1:{port}{suffix}"))
        } else {
            Ok(preview(&origin, port, &suffix))
        }
    }

    fn host(&self, s: &str, scheme: &str) -> Result<String> {
        if let Some(check) = self.check {
            if let Some(port) = s.strip_prefix("127.0.0.1:") {
                let port: u16 = port.parse().map_err(|_| "主机端口无效")?;
                if (52000..=60999).contains(&port) {
                    let real = resolve_port(self.c, self.id, port)?;
                    check(&real)?;
                    return Ok(real.split_once("://").unwrap().1.into());
                }
            }
            return Ok(s.into());
        }
        let url = self.address(&format!("{scheme}://{s}"), scheme)?;
        Ok(url.split_once("://").unwrap().1.to_owned())
    }

    fn text(&self, s: &str, scheme: &str) -> Result<String> {
        if !s.contains('.') && !s.contains("//") && !s.contains(r"\/\/") && !s.contains('%') {
            return Ok(s.into());
        }
        // Only consume the authority. A suffix can contain another URL, including
        // an encoded redirect. Never decode or reserialize unrelated path bytes.
        static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
            let label = r"[a-z0-9_\x{c0}-\x{1fff}\x{3040}-\x{d7ff}\x{f900}-\x{faff}-]+";
            let host = format!(r"(?:\[[0-9a-f:.]+\]|{label}(?:\.{label})*)");
            Regex::new(&format!(r"(?i)(?:(?:https?|wss?):)?(?://|\\/\\/){host}(?::[0-9]+)?|(?:(?:https?|wss?)%3a)?%2f%2f(?:%5b[0-9a-f:%]+%5d|{label}(?:(?:\.|%2e){label})*)(?:%3a[0-9]+)?|{label}(?:\.{label})+")).unwrap()
        });
        let mut result = String::with_capacity(s.len());
        let mut end = 0;
        for m in TOKEN.find_iter(s) {
            let token = m.as_str();
            let mapped = if token.contains('%') {
                let decoded = urlencoding::decode(token)?;
                let changed = self.address(&decoded, scheme)?;
                if changed == decoded {
                    continue;
                }
                urlencoding::encode(&changed).into_owned()
            } else if token.contains('/') {
                if s[m.end()..].starts_with('@')
                    || (s[m.end()..].starts_with(':')
                        && s[m.end()..]
                            .split(['/', ' ', '\n'])
                            .next()
                            .is_some_and(|v| v.contains('@')))
                {
                    return Err("不支持含登录信息的地址".into());
                }
                let delimiter = if token.starts_with(r"\/\/") {
                    r"\/\/"
                } else {
                    "//"
                };
                if let Some(authority) = token
                    .strip_prefix(delimiter)
                    .filter(|_| s[..m.start()].ends_with(':'))
                {
                    // An unsupported scheme keeps its protocol and port. Only
                    // HTTP(S) and WS(S) have virtual loopback origins.
                    let host = authority.split(':').next().unwrap();
                    if authority.starts_with('[') {
                        continue;
                    }
                    format!(
                        "{delimiter}{}{}",
                        self.domain(host)?,
                        &authority[host.len()..]
                    )
                } else if let Some(rest) = token
                    .strip_prefix("//")
                    .filter(|_| s[..m.start()].ends_with('/'))
                {
                    format!("//{}", self.text(rest, scheme)?)
                } else if token.contains(r"\/") {
                    self.address(&token.replace(r"\/", "/"), scheme)?
                        .replace('/', r"\/")
                } else {
                    self.address(token, scheme)?
                }
            } else {
                let lower = token.to_ascii_lowercase();
                if self.check.is_some() && !is_alias(&lower) {
                    continue;
                }
                if self.check.is_none() && !is_domain(&lower) && !self.known(&lower)? {
                    continue;
                }
                self.domain(token)?
            };
            result.push_str(&s[end..m.start()]);
            result.push_str(&mapped);
            end = m.end();
        }
        result.push_str(&s[end..]);
        Ok(result)
    }

    fn known(&self, name: &str) -> Result<bool> {
        if name.parse::<std::net::IpAddr>().is_ok()
            || name.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        {
            return Ok(false);
        }
        Ok(self
            .c
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM virtual_domains WHERE env IN (0,?) AND domain=?)",
            )?
            .query_row(params![self.id, name], |r| r.get(0))?)
    }

    fn form(&self, s: &str, scheme: &str, depth: usize) -> Result<String> {
        let mut out = String::with_capacity(s.len());
        for (i, part) in s.split('&').enumerate() {
            if i > 0 {
                out.push('&')
            }
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            let decoded_key = urlencoding::decode(key)?;
            let mapped_key = self.text(&decoded_key, scheme)?;
            if mapped_key == decoded_key {
                out.push_str(key);
            } else if key.contains('%') {
                out.push_str(&urlencoding::encode(&mapped_key));
            } else {
                out.push_str(&mapped_key);
            }
            if !part.contains('=') {
                continue;
            }
            out.push('=');
            let decoded = value.replace('+', " ");
            let decoded = urlencoding::decode(&decoded)?;
            let changed = self.string(key, &decoded, scheme, depth + 1)?;
            if changed == decoded {
                out.push_str(value)
            } else if value.contains('%') || value.contains('+') {
                let mut encoded = urlencoding::encode(&changed).into_owned();
                if value.contains('+') {
                    encoded = encoded.replace("%20", "+")
                }
                out.push_str(&encoded);
            } else {
                out.push_str(&changed)
            }
        }
        Ok(out)
    }

    // Only replace JSON string literals that actually change. This keeps
    // ordering, whitespace, numeric spelling and unrelated escapes intact.
    fn json(&self, s: &str, scheme: &str, depth: usize) -> Result<String> {
        static STRING: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#""(?:[^"\\]|\\.)*""#).unwrap());
        let mut out = String::with_capacity(s.len());
        let mut end = 0;
        let mut key = String::new();
        for m in STRING.find_iter(s) {
            let token = m.as_str();
            let decoded: String = serde_json::from_str(token)?;
            let changed = if s[m.end()..].trim_start().starts_with(':') {
                key = decoded.to_ascii_lowercase();
                self.text(&decoded, scheme)?
            } else {
                let value = self.string(&key, &decoded, scheme, depth + 1)?;
                key.clear();
                value
            };
            if changed == decoded {
                continue;
            }
            out.push_str(&s[end..m.start()]);
            let mut encoded = serde_json::to_string(&changed)?;
            // A backslash belonging to nested JSON is itself escaped here.
            // Only an odd run before the slash escapes it at this level.
            if token.split_once('/').is_some_and(|(prefix, _)| {
                prefix.bytes().rev().take_while(|b| *b == b'\\').count() & 1 == 1
            }) {
                encoded = encoded.replace('/', r"\/")
            }
            out.push_str(&encoded);
            end = m.end();
        }
        out.push_str(&s[end..]);
        Ok(out)
    }

    fn string(&self, key: &str, s: &str, scheme: &str, depth: usize) -> Result<String> {
        if depth > 48 {
            return Err("地址映射嵌套过深".into());
        }
        if s.is_empty() || s == "null" {
            return Ok(s.into());
        }
        let trimmed = s.trim();
        if matches!(
            key,
            "headerstext" | "requestheaderstext" | "responseheaderstext"
        ) {
            let mut block = String::with_capacity(s.len());
            for line in s.split_inclusive('\n') {
                let content = line.trim_end_matches(['\r', '\n']);
                if let Some((name, raw)) = content
                    .split_once(':')
                    .filter(|(name, _)| !name.contains(' '))
                {
                    let value = raw.trim_start();
                    block.push_str(&content[..content.len() - value.len()]);
                    block.push_str(&self.string(
                        &name.to_ascii_lowercase(),
                        value,
                        scheme,
                        depth + 1,
                    )?);
                } else {
                    block.push_str(&self.text(content, scheme)?)
                }
                block.push_str(&line[content.len()..]);
            }
            return Ok(block);
        }
        if matches!(key, "domain" | "cookiedomain" | "hostname") && !s.contains(['/', ' ', ':']) {
            return self.domain(s);
        }
        if matches!(key, "host" | ":authority") && !s.contains([' ', '/']) {
            return self.host(s, scheme);
        }
        if self.check.is_none()
            && !matches!(key, "type" | "method" | "event" | "tool" | "session")
            && s.len() <= 63
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && (matches!(s, "localhost" | "intranet") || self.known(&s.to_ascii_lowercase())?)
        {
            return self.domain(s);
        }
        if matches!(
            key,
            "url"
                | "documenturl"
                | "requesturl"
                | "responseurl"
                | "origin"
                | "alloworigin"
                | "referer"
                | "referrer"
                | "location"
                | "redirecturl"
                | "toplevelsite"
                | "securityorigin"
                | "urls"
                | "access-control-allow-origin"
        ) && (s.starts_with("//")
            || s.split_once("://").is_some_and(|(p, _)| {
                matches!(
                    p.to_ascii_lowercase().as_str(),
                    "http" | "https" | "ws" | "wss"
                )
            }))
        {
            let start = s.find("//").unwrap() + 2;
            let end = s[start..]
                .find(['/', '?', '#', ',', ';', ' ', '\n'])
                .map_or(s.len(), |i| i + start);
            let mut mapped = self.address(&s[..end], scheme)?;
            mapped.push_str(&self.text(&s[end..], scheme)?);
            return Ok(mapped);
        }
        if trimmed.starts_with(['{', '[', '"']) && serde_json::from_str::<Value>(trimmed).is_ok() {
            return self.json(s, scheme, depth);
        }
        if key == "set-cookie" {
            let mut parts = Vec::new();
            for part in s.split(';') {
                if let Some((k, v)) = part.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("domain") {
                        parts.push(format!("{k}={}", self.domain(v.trim())?));
                        continue;
                    }
                }
                parts.push(self.text(part, scheme)?);
            }
            return Ok(parts.join(";"));
        }
        if looks_form(s)
            && (s.contains('%')
                || s.contains('&')
                || matches!(key, "body" | "postdata" | "requestbody" | "responsebody"))
        {
            return self.form(s, scheme, depth);
        }
        self.text(s, scheme)
    }

    fn visit(&self, v: &mut Value, key: &str, scheme: &str, depth: usize) -> Result<()> {
        match v {
            Value::String(s) => *s = self.string(key, s, scheme, depth)?,
            Value::Array(a) => {
                if depth > 128 {
                    return Err("地址映射结构过深".into());
                }
                for child in a {
                    self.visit(child, key, scheme, depth + 1)?
                }
            }
            Value::Object(map) => {
                if depth > 128 {
                    return Err("地址映射结构过深".into());
                }
                let source = map
                    .get("url")
                    .or_else(|| map.get("request").and_then(|v| v.get("url")))
                    .and_then(Value::as_str);
                let context = source
                    .and_then(|s| s.split_once("://"))
                    .map_or(scheme, |p| p.0)
                    .to_owned();
                let header = if matches!(key, "headers" | "requestheaders" | "responseheaders") {
                    map.get("name")
                        .and_then(Value::as_str)
                        .map(str::to_ascii_lowercase)
                } else {
                    None
                };
                let cookie =
                    map.contains_key("domain") && map.contains_key("name") || key == "cookies";
                let binary = map
                    .get("type")
                    .is_some_and(|v| v == "image" || v == "audio");
                let mime = map
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let encoded = map.get("encoding").is_some_and(|v| v == "base64")
                    || map.get("base64Encoded") == Some(&Value::Bool(true));
                let mut renamed = Vec::new();
                for (field, child) in map.iter_mut() {
                    if field.contains(['.', '/', '%']) {
                        let changed = self.text(field, &context)?;
                        if changed != *field {
                            renamed.push((field.clone(), changed));
                        }
                    }
                    let lower = field.to_ascii_lowercase();
                    let field = if lower == "value" {
                        header.as_deref().unwrap_or("value")
                    } else {
                        &lower
                    };
                    if (field == "name" && header.is_some())
                        || (field == "data" && binary)
                        || (field == "base64"
                            && child.as_str().is_some_and(|s| !s.contains(['.', ':'])))
                        || (self.check.is_some()
                            && ((cookie && matches!(field, "name" | "value" | "path"))
                                || matches!(
                                    field,
                                    "authorization" | "proxy-authorization" | "cookie"
                                )))
                    {
                        continue;
                    }
                    if self.check.is_some()
                        && matches!(
                            field,
                            "alloweddomains"
                                | "expression"
                                | "script"
                                | "selector"
                                | "functiondeclaration"
                                | "extraargs"
                                | "namespace"
                                | "password"
                                | "proxy"
                        )
                    {
                        continue;
                    }
                    if (matches!(field, "text" | "body") && mime.is_some()
                        || matches!(field, "body" | "responsebody" | "postdata" | "requestbody")
                            && encoded)
                        && child.is_string()
                    {
                        let text = child.as_str().unwrap();
                        let bytes = if encoded {
                            STANDARD.decode(text)?
                        } else {
                            text.as_bytes().to_vec()
                        };
                        if let Some(data) =
                            self.payload(mime.as_deref().unwrap_or_default(), &bytes, &context)?
                        {
                            *child = Value::String(if encoded {
                                STANDARD.encode(data)
                            } else {
                                String::from_utf8(data)?
                            });
                        }
                        continue;
                    }
                    self.visit(child, field, &context, depth + 1)?;
                }
                for (old, new) in renamed {
                    let value = map.remove(&old).unwrap();
                    if map.insert(new, value).is_some() {
                        return Err("映射后的字段名重复".into());
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn payload(&self, mime: &str, bytes: &[u8], scheme: &str) -> Result<Option<Vec<u8>>> {
        let mime = mime
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let form = mime == "application/x-www-form-urlencoded";
        if !structured_mime(&mime) {
            return Ok(None);
        }
        let Ok(s) = std::str::from_utf8(bytes) else {
            return Ok(None);
        };
        let changed = if form || looks_form(s) {
            self.form(s, scheme, 0)?
        } else if s.trim_start().starts_with(['{', '[', '"'])
            && serde_json::from_str::<Value>(s).is_ok()
        {
            self.json(s, scheme, 0)?
        } else {
            return Ok(None);
        };
        Ok((changed != s).then(|| changed.into_bytes()))
    }
}

pub(in crate::lite) fn looks_form(s: &str) -> bool {
    s.split_once('=').is_some_and(|(key, _)| {
        !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-+.%[]".contains(&b))
    })
}

pub(in crate::lite) fn structured_mime(mime: &str) -> bool {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    mime.is_empty()
        || mime.starts_with("text/")
        || mime == "application/json"
        || mime.ends_with("+json")
        || mime == "application/x-www-form-urlencoded"
}

pub(in crate::lite) fn mime_type(meta: &Value) -> &str {
    meta["headers"]
        .as_object()
        .and_then(|h| {
            h.iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        })
        .and_then(|(_, v)| v.as_str())
        .or_else(|| meta["mimeType"].as_str())
        .unwrap_or_default()
}
pub(in crate::lite) fn body(
    c: &Connection,
    id: i64,
    meta: &Value,
    bytes: &[u8],
) -> Result<Option<Vec<u8>>> {
    let mime = mime_type(meta);
    let scheme = meta["url"]
        .as_str()
        .and_then(|s| s.split_once("://"))
        .map_or("https", |v| v.0);
    Mapper { c, id, check: None }.payload(mime, bytes, scheme)
}
