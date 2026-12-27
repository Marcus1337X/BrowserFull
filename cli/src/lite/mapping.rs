use super::*;
use rusqlite::TransactionBehavior;
use std::{collections::HashSet, io::ErrorKind, net::TcpListener};
use url::Url;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS virtual_enabled(env INTEGER PRIMARY KEY);
CREATE TABLE IF NOT EXISTS virtual_origins(
    env INTEGER NOT NULL,
    origin TEXT NOT NULL,
    port INTEGER NOT NULL CHECK(port BETWEEN 52000 AND 60999),
    PRIMARY KEY(env, origin),
    UNIQUE(env, port)
);
CREATE TABLE IF NOT EXISTS virtual_entry(
    env INTEGER PRIMARY KEY, origin TEXT NOT NULL, suffix TEXT NOT NULL
);";

pub(super) fn inherit(c: &Connection, source: i64, target: i64) -> Result<()> {
    c.execute(
        "INSERT INTO virtual_enabled SELECT ? FROM virtual_enabled WHERE env=?",
        params![target, source],
    )?;
    c.execute(
        "INSERT INTO virtual_origins(env,origin,port)
         SELECT ?,origin,port FROM virtual_origins WHERE env=?",
        params![target, source],
    )?;
    c.execute(
        "INSERT INTO virtual_entry SELECT ?,origin,suffix FROM virtual_entry WHERE env=?",
        params![target, source],
    )?;
    Ok(())
}

pub(super) fn enabled(c: &Connection, id: i64) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM virtual_enabled WHERE env=?)",
        [id],
        |r| r.get(0),
    )?)
}

pub(super) fn set_enabled(c: &Connection, id: i64, on: bool) -> Result<()> {
    if on {
        c.execute("INSERT OR IGNORE INTO virtual_enabled VALUES(?)", [id])?;
    } else {
        c.execute("DELETE FROM virtual_enabled WHERE env=?", [id])?;
    }
    Ok(())
}

fn parse(input: &str) -> Result<(String, String)> {
    let input = input.trim();
    let raw = match input.split_once("://") {
        Some((scheme, _)) if !scheme.contains(['/', '?', '#']) => input.to_owned(),
        _ => format!("https://{input}"),
    };
    let (_, rest) = raw.split_once("://").unwrap();
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    if end == 0 || rest[..end].contains(['@', '\\']) || raw.chars().any(char::is_control) {
        return Err("目标地址无效或包含登录信息".into());
    }
    let url = Url::parse(&raw).map_err(|_| "目标地址无效")?;
    if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
        return Err("仅支持 HTTP、HTTPS、WS 和 WSS".into());
    }
    if url.host_str() == Some("127.0.0.1") {
        return Err("目标不能是虚拟回环地址".into());
    }
    Ok((url.origin().ascii_serialization(), rest[end..].to_owned()))
}

fn choose_port(used: &HashSet<u16>, start: u16) -> Result<u16> {
    // A random starting point followed by one bounded walk covers the entire pool.
    for offset in 0..9000 {
        let port = 52000 + (start + offset) % 9000;
        if used.contains(&port) || matches!(port, 54321..=54323 | 55000 | 55555 | 60000) {
            continue;
        }
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(_) => return Ok(port),
            Err(e) if matches!(e.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err("虚拟端口已耗尽".into())
}

fn allocate(c: &Connection, id: i64, origin: &str) -> Result<u16> {
    if let Some(port) = c
        .query_row(
            "SELECT port FROM virtual_origins WHERE env=? AND origin=?",
            params![id, origin],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(port);
    }
    let mut query = c.prepare("SELECT port FROM virtual_origins WHERE env=?")?;
    let used = query
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<HashSet<u16>>>()?;
    let port = choose_port(&used, (number() % 9000) as u16)?;
    c.execute(
        "INSERT INTO virtual_origins(env,origin,port) VALUES(?,?,?)",
        params![id, origin, port],
    )?;
    Ok(port)
}

fn virtual_scheme(origin: &str) -> &'static str {
    if origin.starts_with("ws") {
        "ws"
    } else {
        "http"
    }
}

fn preview(origin: &str, port: u16, suffix: &str) -> String {
    let scheme = virtual_scheme(origin);
    format!("{scheme}://127.0.0.1:{port}{suffix}")
}

// Only typed address fields may initiate navigation. Never substitute text in
// executable scripts, selectors, file names, or the allowlist itself.
fn restore(c: &Connection, id: i64, raw: &str) -> Result<Option<String>> {
    if !raw.contains("127.0.0.1") {
        return Ok(None);
    }
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Ok(None);
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let Some(port) = authority.strip_prefix("127.0.0.1:") else {
        return Ok(None);
    };
    let port: u16 = port.parse().map_err(|_| "虚拟地址格式错误")?;
    if !(52000..=60999).contains(&port) {
        return Ok(None);
    }
    let origin: String = c
        .query_row(
            "SELECT origin FROM virtual_origins WHERE env=? AND port=?",
            params![id, port],
            |r| r.get(0),
        )
        .optional()?
        .ok_or("虚拟入口不存在或不属于当前环境")?;
    if !scheme.eq_ignore_ascii_case(virtual_scheme(&origin)) {
        return Err("虚拟入口协议不匹配".into());
    }
    let url = Url::parse(&origin).map_err(|_| "映射数据无效")?;
    if !matches!(url.scheme(), "http" | "https" | "ws" | "wss")
        || url.origin().ascii_serialization() != origin
        || url.host_str() == Some("127.0.0.1")
    {
        return Err("映射数据无效".into());
    }
    Ok(Some(format!("{origin}{}", &rest[end..])))
}

fn check_target(url: &str, domains: &str) -> Result<()> {
    crate::native::network::DomainFilter::new(domains)
        .check_url(url)
        .map_err(|_| "映射目标未获允许".into())
}

pub(super) fn inbound(c: &Connection, id: i64, args: &mut Value) -> Result<()> {
    let Some(raw) = args["url"].as_str() else {
        return Ok(());
    };
    let Some(url) = restore(c, id, raw)? else {
        return Ok(());
    };
    // A loopback alias conveys no trust. Keep the browser's own policy intact.
    if let Some(allowed) = args["allowedDomains"].as_array() {
        let names = allowed
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(",");
        check_target(&url, &names)?;
    }
    if let Some(names) = env::var_os("AGENT_BROWSER_ALLOWED_DOMAINS") {
        check_target(&url, names.to_str().ok_or("域名白名单无效")?)?;
    } else if let Some(names) = crate::flags::load_config(&[])?.allowed_domains {
        check_target(&url, &names.join(","))?;
    }
    args["url"] = Value::String(url);
    Ok(())
}

// Match the origin only, preserving original path/query bytes and JSON escaping.
fn mask_text(c: &Connection, id: i64, s: &str) -> Result<String> {
    static ORIGIN: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| {
        regex_lite::Regex::new(r#"(?i)\b(?:https?|wss?):(?://|\\/\\/)(?:\[[0-9a-f:.]+\]|[a-z0-9_.%\x80-\x{10ffff}-]+)(?::[0-9]+)?"#).unwrap()
    });
    let mut out = String::with_capacity(s.len());
    let mut pos = 0;
    for m in ORIGIN.find_iter(s) {
        let escaped = m.as_str().contains('\\');
        let address = m.as_str().replace("\\/", "/");
        let Ok(url) = Url::parse(&address) else {
            continue;
        };
        if url.host_str() == Some("127.0.0.1") {
            continue;
        }
        if s[m.end()..].starts_with('@') {
            return Err("不支持含登录信息的地址".into());
        }
        let origin = url.origin().ascii_serialization();
        let port = allocate(c, id, &origin)?;
        out.push_str(&s[pos..m.start()]);
        let mapped = preview(&origin, port, "");
        if escaped {
            out.push_str(&mapped.replace('/', "\\/"))
        } else {
            out.push_str(&mapped)
        }
        pos = m.end();
    }
    out.push_str(&s[pos..]);
    Ok(out)
}

pub(super) fn outbound(c: &Connection, id: i64, value: &mut Value) -> Result<()> {
    match value {
        Value::String(s) if s.contains("://") || s.contains(r":\/\/") => *s = mask_text(c, id, s)?,
        Value::Array(items) => {
            for item in items {
                outbound(c, id, item)?
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                outbound(c, id, v)?
            }
        }
        _ => (),
    }
    Ok(())
}

pub(super) fn assign(c: &mut Connection, id: i64, input: &str) -> Result<String> {
    let (origin, suffix) = parse(input)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    select(&tx, &json!({"id":id}))?.ok_or("环境不存在")?;
    let port = allocate(&tx, id, &origin)?;
    tx.execute(
        "INSERT OR REPLACE INTO virtual_entry(env,origin,suffix) VALUES(?,?,?)",
        params![id, origin, suffix],
    )?;
    tx.commit()?;
    Ok(preview(&origin, port, &suffix))
}

pub(super) fn entry(c: &Connection, id: i64) -> Result<(String, String)> {
    let row = c
        .query_row(
            "SELECT e.origin,e.suffix,m.port FROM virtual_entry e
         LEFT JOIN virtual_origins m USING(env,origin) WHERE e.env=?",
            [id],
            |r| {
                let origin: String = r.get(0)?;
                let suffix: String = r.get(1)?;
                Ok((
                    format!("{origin}{suffix}"),
                    preview(&origin, r.get(2)?, &suffix),
                ))
            },
        )
        .optional()?;
    Ok(row.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_are_scoped_reversible_and_not_trusted_as_localhost() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = db(dir.path()).unwrap();
        register(&c, &json!({}), Some(111111)).unwrap();
        register(&c, &json!({}), Some(222222)).unwrap();
        let url = "https://example.org:8443/a%2Fb?q=%23#part";
        let alias = assign(&mut c, 111111, url).unwrap();
        assert!(!enabled(&c, 111111).unwrap());
        set_enabled(&c, 111111, true).unwrap();
        assert!(enabled(&c, 111111).unwrap());
        assert!(!enabled(&c, 222222).unwrap());
        assert_eq!(restore(&c, 111111, &alias).unwrap().as_deref(), Some(url));
        assert!(restore(&c, 222222, &alias).is_err());
        assert!(restore(&c, 111111, &alias.replace("http:", "ws:")).is_err());
        assert!(restore(&c, 111111, "http://127.0.0.1:3000")
            .unwrap()
            .is_none());
        let mut denied = json!({"url":alias,"allowedDomains":["127.0.0.1"]});
        assert!(inbound(&c, 111111, &mut denied).is_err());
        assert_eq!(denied["url"], alias);
        assert!(check_target(url, "example.org").is_ok());
        let mut response = json!({"items":[url,100,true,null,{"link":"wss://x.example.org/path"}],
             "text":format!("GET {url}"),"nested":r#"{"link":"https:\/\/example.org:8443\/path"}"#});
        outbound(&c, 111111, &mut response).unwrap();
        assert_eq!(response["items"][0], alias);
        assert_eq!(response["text"], format!("GET {alias}"));
        assert_eq!(response["items"][1], 100);
        assert!(!response.to_string().contains("example.org"));
        assert_eq!(
            restore(&c, 111111, response["items"][4]["link"].as_str().unwrap())
                .unwrap()
                .as_deref(),
            Some("wss://x.example.org/path")
        );
        let once = response.clone();
        outbound(&c, 111111, &mut response).unwrap();
        assert_eq!(response, once);
    }

    #[test]
    fn canonical_origins_preserve_the_raw_suffix() {
        assert_eq!(
            parse("BÜCHER.example:443/a%2Fb?q=%23#x").unwrap(),
            (
                "https://xn--bcher-kva.example".into(),
                "/a%2Fb?q=%23#x".into()
            )
        );
        assert_eq!(parse("ws://[0:0::1]:80").unwrap().0, "ws://[::1]");
        assert_eq!(
            parse("HTTP://Example.org:81").unwrap().0,
            "http://example.org:81"
        );
        for bad in [
            "",
            "https:///path",
            "ftp://example.org",
            "user:pass@example.org",
            "127.1",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn occupied_and_exhausted_pools() {
        let port = choose_port(&HashSet::new(), 0).unwrap();
        let _busy = TcpListener::bind(("127.0.0.1", port)).unwrap();
        assert_ne!(choose_port(&HashSet::new(), port - 52000).unwrap(), port);
        assert!(choose_port(&(52000..=60999).collect(), 8999).is_err());
    }

    #[test]
    fn concurrent_assignment_survives_reopen_copy_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = db(dir.path()).unwrap();
        register(&c, &json!({}), Some(111111)).unwrap();
        register(&c, &json!({}), Some(222222)).unwrap();
        let gate = std::sync::Barrier::new(4);
        let assign_same = || {
            gate.wait();
            let mut conn = db(dir.path()).unwrap();
            assign(&mut conn, 111111, "example.org/path").unwrap()
        };
        let values = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4).map(|_| scope.spawn(assign_same)).collect();
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert!(values.iter().all(|v| v == &values[0]));
        assert_eq!(entry(&c, 111111).unwrap().1, values[0]);
        assert_eq!(entry(&c, 222222).unwrap(), Default::default());
        inherit(&c, 111111, 222222).unwrap();
        let other = assign(&mut c, 222222, "http://example.org/path").unwrap();
        assert_ne!(other, values[0]);
        manage(
            &c,
            dir.path(),
            &json!({"id":111111,"action":"delete"}),
            None,
        )
        .unwrap();
        assert!(assign(&mut c, 111111, "example.org").is_err());
        assert_eq!(entry(&c, 111111).unwrap(), Default::default());
        assert_eq!(entry(&c, 222222).unwrap().1, other);
        assert_eq!(
            assign(&mut c, 222222, "example.org/path").unwrap(),
            values[0]
        );
    }
}
