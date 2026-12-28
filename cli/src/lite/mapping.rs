use super::*;
use rusqlite::TransactionBehavior;
use std::{collections::HashSet, io::ErrorKind, net::TcpListener};
use url::Url;
mod transform;
#[cfg(test)]
use transform::body;
pub(super) use transform::{looks_form, mime_type, outbound, structured_mime};

// Keep one snapshot of both switches and the rules for the entire call.
pub(super) struct Filters {
    pub domains: bool,
    words: keywords::Rules,
}

impl Filters {
    pub fn load(c: &Connection) -> Result<Self> {
        Ok(Self {
            domains: enabled(c)?,
            words: keywords::Rules::load(c)?,
        })
    }

    pub fn for_tool(c: &Connection, name: &str) -> Result<Self> {
        if keywords::opaque_tool(name) {
            return Ok(Self {
                domains: enabled(c)?,
                words: Default::default(),
            });
        }
        Self::load(c)
    }

    pub fn active(&self) -> bool {
        self.domains || self.words.active()
    }

    pub fn restore_words(&self, c: &Connection, args: &mut Value) -> Result<()> {
        self.words.view(c).apply(args, true)
    }

    pub fn inbound(&self, c: &Connection, id: i64, args: &mut Value) -> Result<()> {
        self.restore_words(c, args)?;
        if self.domains {
            inbound(c, id, args)?;
        }
        Ok(())
    }

    pub fn outbound(&self, c: &Connection, id: i64, data: &mut Value) -> Result<()> {
        if self.domains {
            outbound(c, id, data)?;
        }
        self.words.view(c).apply(data, false)
    }

    pub fn body(
        &self,
        c: &Connection,
        id: i64,
        meta: &Value,
        bytes: &[u8],
    ) -> Result<Option<Vec<u8>>> {
        let mapped = if self.domains {
            transform::body(c, id, meta, bytes)?
        } else {
            None
        };
        let changed =
            self.words
                .view(c)
                .body(mime_type(meta), mapped.as_deref().unwrap_or(bytes), false)?;
        Ok(changed.or(mapped))
    }
}

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS virtual_enabled(env INTEGER PRIMARY KEY);
CREATE TABLE IF NOT EXISTS virtual_domains(
    env INTEGER NOT NULL, domain TEXT NOT NULL, alias TEXT NOT NULL,
    PRIMARY KEY(env, domain), UNIQUE(env, alias)
);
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

// Environment IDs are six digits. Scope 0 holds the switch and manually
// assigned entries. Discovered origins and old references stay profile-local.
pub(super) fn migrate(c: &Connection) -> Result<()> {
    if !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM virtual_enabled WHERE env<>0)
         OR (NOT EXISTS(SELECT 1 FROM virtual_entry WHERE env=0)
             AND EXISTS(SELECT 1 FROM virtual_entry WHERE env<>0))",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let tx = rusqlite::Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "INSERT OR IGNORE INTO virtual_entry(env,origin,suffix)
         SELECT 0,e.origin,e.suffix FROM virtual_entry e JOIN env p ON p.id=e.env
         LEFT JOIN virtual_enabled v ON v.env=e.env
         ORDER BY v.env IS NOT NULL DESC,p.selected DESC,e.env LIMIT 1;
         INSERT OR IGNORE INTO virtual_origins(env,origin,port)
         SELECT 0,e.origin,m.port FROM virtual_entry e JOIN virtual_origins m USING(env,origin)
         JOIN env p ON p.id=e.env LEFT JOIN virtual_enabled v ON v.env=e.env
         ORDER BY v.env IS NOT NULL DESC,p.selected DESC,e.env;
         INSERT OR IGNORE INTO virtual_enabled SELECT 0 WHERE EXISTS(SELECT 1 FROM virtual_enabled);
         DELETE FROM virtual_enabled WHERE env<>0;",
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn inherit(c: &Connection, source: i64, target: i64) -> Result<()> {
    c.execute(
        "INSERT INTO virtual_domains SELECT ?,domain,alias FROM virtual_domains WHERE env=?",
        params![target, source],
    )?;
    c.execute(
        "INSERT INTO virtual_origins(env,origin,port)
         SELECT ?,origin,port FROM virtual_origins WHERE env=?",
        params![target, source],
    )?;
    Ok(())
}

pub(super) fn enabled(c: &Connection) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM virtual_enabled WHERE env=0)",
        [],
        |r| r.get(0),
    )?)
}

pub(super) fn set_enabled(c: &Connection, on: bool) -> Result<()> {
    if on {
        c.execute("INSERT OR IGNORE INTO virtual_enabled VALUES(0)", [])?;
    } else {
        c.execute("DELETE FROM virtual_enabled WHERE env=0", [])?;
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
            "SELECT port FROM virtual_origins WHERE env IN (0,?) AND origin=? ORDER BY env LIMIT 1",
            params![id, origin],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(port);
    }
    // Avoid reusing an identifier from another profile for a different origin.
    let mut query = c.prepare("SELECT DISTINCT port FROM virtual_origins")?;
    let used = query
        .query_map([], |r| r.get(0))?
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

// Only configured entries are shared. Other profiles' discovered ports are not valid.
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
    let origin = resolve_port(c, id, port)?;
    if !scheme.eq_ignore_ascii_case(virtual_scheme(&origin)) {
        return Err("虚拟入口协议不匹配".into());
    }
    Ok(Some(format!("{origin}{}", &rest[end..])))
}

fn resolve_port(c: &Connection, id: i64, port: u16) -> Result<String> {
    let origin: String = c
        .query_row(
            "SELECT origin FROM virtual_origins WHERE env IN (0,?) AND port=? ORDER BY env LIMIT 1",
            params![id, port],
            |r| r.get(0),
        )
        .optional()?
        .ok_or("虚拟入口不存在或不属于当前环境")?;
    let url = Url::parse(&origin).map_err(|_| "映射数据无效")?;
    if !matches!(url.scheme(), "http" | "https" | "ws" | "wss")
        || url.origin().ascii_serialization() != origin
        || url.host_str() == Some("127.0.0.1")
    {
        return Err("映射数据无效".into());
    }
    Ok(origin)
}

fn check_target(url: &str, domains: &str) -> Result<()> {
    crate::native::network::DomainFilter::new(domains)
        .check_url(url)
        .map_err(|_| {
            if domains.trim() == "127.0.0.1" {
                "映射目标未获允许：当前白名单仅允许本机，虚拟入口可能指向远程网站。".into()
            } else {
                "映射目标未获允许".into()
            }
        })
}

pub(super) fn inbound(c: &Connection, id: i64, args: &mut Value) -> Result<()> {
    let mut copy = args.clone();
    transform::inbound(c, id, &mut copy, |real| authorize(args, real))?;
    *args = copy;
    Ok(())
}

fn authorize(args: &Value, url: &str) -> Result<()> {
    // A loopback alias conveys no trust. Keep the browser's own policy intact.
    if let Some(allowed) = args["allowedDomains"].as_array() {
        let names = allowed
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(",");
        check_target(url, &names)?;
    }
    if let Some(names) = env::var_os("AGENT_BROWSER_ALLOWED_DOMAINS") {
        check_target(url, names.to_str().ok_or("域名白名单无效")?)?;
    } else if let Some(names) = crate::flags::load_config(&[])?.allowed_domains {
        check_target(url, &names.join(","))?;
    }
    Ok(())
}

// HAR is an export copy. Transform it before the first byte reaches the destination.
pub(crate) fn map_har(har: &mut Value) -> std::result::Result<(), String> {
    with_active_mapping(|c, id| Filters::load(c)?.outbound(c, id, har))
}

// Cookie JSON files are read in the tool subprocess, after the normal
// argument boundary. Restore only CDP CookieParam fields, never the value.
pub(crate) fn restore_cookie_file(
    raw: &str,
    cookies: &mut [Value],
) -> std::result::Result<(), String> {
    if !raw.trim_start().starts_with('[') {
        return Ok(());
    }
    with_active_mapping(|c, id| {
        if !enabled(c)? {
            return Ok(());
        }
        let items: Vec<Value> = serde_json::from_str(raw)?;
        for (cookie, source) in cookies.iter_mut().zip(items) {
            if source["partitionKeyOpaque"] == true {
                return Err("不能恢复不透明 Cookie 分区".into());
            }
            for key in [
                "path",
                "domain",
                "url",
                "secure",
                "httpOnly",
                "sameSite",
                "partitionKey",
                "expires",
            ] {
                if !(source[key].is_null() || key == "expires" && source["session"] == true) {
                    cookie[key] = source[key].clone();
                }
            }
            inbound(c, id, cookie)?;
            if let Some(domain) = cookie["domain"].as_str() {
                let host = domain.trim_start_matches('.');
                authorize(&Value::Null, &format!("https://{host}"))?;
                if source["hostOnly"] == true
                    || (source["hostOnly"].is_null() && !domain.starts_with('.'))
                {
                    let scheme = if cookie["secure"] == true {
                        "https"
                    } else {
                        "http"
                    };
                    let target = format!("{scheme}://{host}/");
                    if cookie["url"].is_null() {
                        cookie["url"] = json!(target)
                    } else if Url::parse(cookie["url"].as_str().ok_or("Cookie URL 无效")?)?
                        .host_str()
                        != Some(host)
                    {
                        return Err("Cookie 主机不匹配".into());
                    }
                    cookie.as_object_mut().unwrap().remove("domain");
                }
            }
        }
        Ok(())
    })
}

fn with_active_mapping(
    f: impl FnOnce(&Connection, i64) -> Result<()>,
) -> std::result::Result<(), String> {
    let Some(env) = env::var_os("BROWSERFULL_ENV") else {
        return Ok(());
    };
    let id = env
        .to_string_lossy()
        .parse::<i64>()
        .map_err(|_| "环境编号无效")?;
    (|| -> Result<()> {
        let mut c = db(&root())?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        f(&tx, id)?;
        tx.commit()?;
        Ok(())
    })()
    .map_err(|e| e.to_string())
}

pub(super) fn assign(c: &mut Connection, input: &str) -> Result<String> {
    let (origin, suffix) = parse(input)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let alias = transform::entry_url(&tx, 0, &format!("{origin}{suffix}"))?;
    tx.execute(
        "INSERT OR REPLACE INTO virtual_entry(env,origin,suffix) VALUES(0,?,?)",
        params![origin, suffix],
    )?;
    tx.commit()?;
    Ok(alias)
}

pub(super) fn entry(c: &Connection) -> Result<(String, String)> {
    let row = c
        .query_row(
            "SELECT e.origin,e.suffix,m.port FROM virtual_entry e
         LEFT JOIN virtual_origins m USING(env,origin) WHERE e.env=0",
            [],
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
    if let Some((target, alias)) = row {
        if restore(c, 0, &alias)?.as_ref() != Some(&target) {
            return Err("入口映射数据无效".into());
        }
        let mapped = transform::entry_url(c, 0, &target)?;
        return Ok((target, mapped));
    }
    Ok(Default::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_mcp_views_dynamic_keys_and_nested_targets_round_trip() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut c = db(dir.path())?;
        let id = 111111;
        register(&c, &json!({}), Some(id))?;
        let host = "www.example.com";
        let url="https://www.example.com/a%2Fb?to=https%3A%2F%2Flogin.example.com%2Fnext%3Fx%3D1&v=a+b#www.example.com";
        let alias = assign(&mut c, url)?;
        assert!(!alias.contains("example.com"), "{alias}");
        assert_eq!(entry(&c)?, (url.to_owned(), alias.clone()));
        let data = json!({
            (host):"api.intranet","path":url,"file":host,"type":host,"event":host,"method":host,
            "version":host,"requestId":host,"location":host,"body":host,
            "error":format!("请求失败：{host}，请重试（{host}）"),
            "multi":"https://www.example.com/a,https://login.example.com/b",
            "other":"ftp://www.example.com:2121/pub",
            "form":"www.example.com=1&target=https%3A%2F%2Fwww.example.com%2F",
            "encoded":"https%3A%2F%2Fwww.example.com%2F",
            "nested":r#"{"www.example.com":"https://www.example.com/?next=https://login.example.com/a"}"#
        });
        let original = json!({"content":[{"type":"text","text":data.to_string()}],"structuredContent":{"response":{"data":{"result":data}}}});
        let mut result = original.clone();
        outbound(&c, id, &mut result)?;
        let serialized = result.to_string();
        for real in ["example.com", "api.intranet"] {
            assert!(!serialized.contains(real), "{serialized}");
        }
        let typed = &result["structuredContent"]["response"]["data"]["result"];
        assert_eq!(typed["path"], alias);
        assert!(typed["other"]
            .as_str()
            .unwrap()
            .ends_with(".invalid:2121/pub"));
        assert_eq!(
            &serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap())?,
            typed
        );
        let once = result.clone();
        outbound(&c, id, &mut result)?;
        assert_eq!(result, once);
        inbound(&c, id, &mut result)?;
        assert_eq!(result, original);
        let mut navigation = json!({"url":alias,"allowedDomains":[host]});
        assert!(inbound(&c, id, &mut navigation).is_err());
        for internal in ["web01", "service.zone.privatecluster"] {
            let target = format!("http://{internal}:8080/");
            assign(&mut c, &target)?;
            let mut plain = json!({"server":internal});
            outbound(&c, id, &mut plain)?;
            assert!(plain["server"].as_str().unwrap().ends_with(".invalid"));
            inbound(&c, id, &mut plain)?;
            assert_eq!(plain["server"], internal);
        }
        Ok(())
    }

    #[test]
    fn headers_nested_forms_and_domain_cookies_round_trip() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let c = db(dir.path())?;
        let id = 111111;
        register(&c, &json!({}), Some(id))?;
        let nested = r#"{ "a" : [null,true,1.00, "https:\/\/shop.example.test\/a%2F#b", "shop.example.test"] }"#;
        let form = format!("data={}&empty=&t=a+b&v=2", urlencoding::encode(nested));
        let original = json!({
            "url":"https://shop.example.test/cart?a=1#ok",
            "headers":{"Host":"shop.example.test","Origin":"null","Location":"//api.example.test/v1","Referer":"https://shop.example.test/%3A","Set-Cookie":"x=42; Domain=.example.test; HttpOnly; Secure; SameSite=None"},
            "redirectURL":"../next?step=2",
            "cookies":[{"domain":".example.test","path":"/","secure":true,"httpOnly":true,"sameSite":"None","partitionKey":{"topLevelSite":"https://shop.example.test","hasCrossSiteAncestor":true},"expires":2000000000},
            {"domain":"shop.example.test","hostOnly":true}],
            "postData":form,"nested":serde_json::to_string(&json!({"a":nested}))?,
            "headersList":[{"name":"X-Test","value":"https://shop.example.test"}]
        });
        let mut mapped = original.clone();
        outbound(&c, id, &mut mapped)?;
        assert!(!mapped.to_string().contains("example.test"), "{mapped}");
        assert_eq!(mapped["headers"]["Origin"], "null");
        assert_eq!(mapped["redirectURL"], original["redirectURL"]);
        assert_eq!(
            mapped["headers"]["Host"],
            mapped["url"].as_str().unwrap().split('/').nth(2).unwrap()
        );
        let parent = mapped["cookies"][0]["domain"].as_str().unwrap();
        assert!(
            parent.starts_with('.')
                && mapped["cookies"][1]["domain"]
                    .as_str()
                    .unwrap()
                    .ends_with(parent)
        );
        assert!(inbound(&c, 222222, &mut mapped.clone()).is_err());
        inbound(&c, id, &mut mapped)?;
        assert_eq!(mapped, original);
        Ok(())
    }

    #[test]
    fn har_binary_and_event_output_use_the_same_origins() -> Result<()> {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let dir = tempfile::tempdir()?;
        let c = db(dir.path())?;
        let id = 111111;
        register(&c, &json!({}), Some(id))?;
        let source = "http://api.example.org:8080/path";
        let json = serde_json::to_vec(&json!({"link":source}))?;
        let untouched = STANDARD.encode([0, 255, 0, 12]);
        let mut har = json!({"request":{"url":source,"headers":[{"name":"Host","value":"api.example.org:8080"}]},
            "response":{"content":{"mimeType":"application/json","text":STANDARD.encode(&json),"encoding":"base64"},"status":301,"redirectURL":"//cdn.example.org/img"},
            "picture":{"type":"image","mimeType":"image/png","data":untouched},"timings":{"wait":2.125}});
        outbound(&c, id, &mut har)?;
        let body = body(&c, id, &json!({"mimeType":"application/json"}), &json)?.unwrap();
        assert_eq!(har["response"]["content"]["text"], STANDARD.encode(&body));
        assert_eq!(
            serde_json::from_slice::<Value>(&body)?["link"],
            har["request"]["url"]
        );
        assert_eq!(
            har["request"]["headers"][0]["value"],
            har["request"]["url"]
                .as_str()
                .unwrap()
                .split('/')
                .nth(2)
                .unwrap()
        );
        assert_eq!(har["picture"]["data"], untouched);
        assert_eq!(har["timings"]["wait"], 2.125);
        assert_eq!(har["response"]["status"], 301);
        Ok(())
    }

    #[test]
    fn global_entries_are_reversible_and_not_trusted_as_localhost() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = db(dir.path()).unwrap();
        register(&c, &json!({}), Some(111111)).unwrap();
        register(&c, &json!({}), Some(222222)).unwrap();
        let url = "https://example.org:8443/a%2Fb?q=%23#part";
        let alias = assign(&mut c, url).unwrap();
        assert!(!enabled(&c).unwrap());
        set_enabled(&c, true).unwrap();
        assert!(enabled(&c).unwrap());
        assert_eq!(restore(&c, 111111, &alias).unwrap().as_deref(), Some(url));
        assert_eq!(restore(&c, 222222, &alias).unwrap().as_deref(), Some(url));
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
    fn upgrade_shares_configured_entries_and_preserves_local_references() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let c = db(dir.path())?;
        register(&c, &json!({}), Some(111111))?;
        register(&c, &json!({}), Some(222222))?;
        c.execute_batch(
            "INSERT INTO virtual_enabled VALUES(222222);
             INSERT INTO virtual_entry VALUES(111111,'https://example.test','/a'),
                                             (222222,'https://example.test','/b');
             INSERT INTO virtual_origins VALUES(111111,'https://example.test',52101),
                                               (222222,'https://example.test',52102),
                                               (111111,'https://private.test',52103);",
        )?;
        drop(c);
        let c = db(dir.path())?;
        assert!(enabled(&c)?);
        assert_eq!(entry(&c)?.1, "http://127.0.0.1:52102/b");
        register(&c, &json!({}), Some(333333))?;
        for id in [111111, 222222, 333333] {
            let mut data = json!({"url":"https://example.test/b"});
            outbound(&c, id, &mut data)?;
            assert_eq!(data["url"], "http://127.0.0.1:52102/b");
            inbound(&c, id, &mut data)?;
            assert_eq!(data["url"], "https://example.test/b");
        }
        assert_eq!(resolve_port(&c, 111111, 52101)?, "https://example.test");
        assert!(resolve_port(&c, 222222, 52103).is_err());
        set_enabled(&c, false)?;
        assert!(!enabled(&db(dir.path())?)?);
        Ok(())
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
            assign(&mut conn, "example.org/path").unwrap()
        };
        let values = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4).map(|_| scope.spawn(assign_same)).collect();
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert!(values.iter().all(|v| v == &values[0]));
        assert_eq!(entry(&c).unwrap().1, values[0]);
        inherit(&c, 111111, 222222).unwrap();
        let other = assign(&mut c, "http://example.org/path").unwrap();
        assert_ne!(other, values[0]);
        manage(
            &c,
            dir.path(),
            &json!({"id":111111,"action":"delete"}),
            None,
        )
        .unwrap();
        assert_eq!(entry(&c).unwrap().1, other);
        assert_eq!(
            restore(&c, 222222, &other).unwrap().as_deref(),
            Some("http://example.org/path")
        );
        assert_eq!(assign(&mut c, "example.org/path").unwrap(), values[0]);
    }
}
