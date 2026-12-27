use super::*;
use rusqlite::TransactionBehavior;
use std::{collections::HashSet, io::ErrorKind, net::TcpListener};
use url::Url;

pub(super) const SCHEMA: &str = "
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

fn preview(origin: &str, port: u16, suffix: &str) -> String {
    let scheme = if origin.starts_with("ws") {
        "ws"
    } else {
        "http"
    };
    format!("{scheme}://127.0.0.1:{port}{suffix}")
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
