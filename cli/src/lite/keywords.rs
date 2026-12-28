//! Global keyword substitutions on tool copies. No rules are sent to the browser.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use regex_lite::Regex;
use std::{collections::HashMap, sync::LazyLock};

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS keyword_settings(id INTEGER PRIMARY KEY CHECK(id=1));
CREATE TABLE IF NOT EXISTS keyword_rules(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    original TEXT NOT NULL UNIQUE CHECK(length(trim(original))>0),
    replacement TEXT NOT NULL UNIQUE CHECK(length(trim(replacement))>0 AND replacement<>original),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1))
);";

pub(super) fn enabled(c: &Connection) -> Result<bool> {
    Ok(
        c.query_row("SELECT EXISTS(SELECT 1 FROM keyword_settings)", [], |r| {
            r.get(0)
        })?,
    )
}

pub(super) fn set_enabled(c: &Connection, on: bool) -> Result<()> {
    if on {
        c.execute("INSERT OR IGNORE INTO keyword_settings VALUES(1)", [])?;
    } else {
        c.execute("DELETE FROM keyword_settings", [])?;
    }
    Ok(())
}

pub(super) struct Rule {
    pub id: i32,
    pub original: String,
    pub replacement: String,
    pub enabled: bool,
}

pub(super) fn list(c: &Connection) -> Result<Vec<Rule>> {
    let mut stmt =
        c.prepare("SELECT id,original,replacement,enabled FROM keyword_rules ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok(Rule {
            id: r.get(0)?,
            original: r.get(1)?,
            replacement: r.get(2)?,
            enabled: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn save(c: &mut Connection, id: i32, original: &str, replacement: &str) -> Result<()> {
    save_all(c, &[(id, original, replacement)])
}

pub(super) fn save_all(c: &mut Connection, rows: &[(i32, &str, &str)]) -> Result<()> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for &(id, original, replacement) in rows {
        save_row(&tx, id, original, replacement).map_err(|e| format!("{original} · {e}"))?;
    }
    tx.commit()?;
    Ok(())
}

fn save_row(tx: &Connection, id: i32, original: &str, replacement: &str) -> Result<()> {
    let (a, b) = (original.trim(), replacement.trim());
    if a.is_empty() || b.is_empty() {
        return Err("请填写原词和替换词".into());
    }
    let left = a.to_lowercase();
    let right = b.to_lowercase();
    if left == right {
        return Err("原词与替换词不能相同".into());
    }
    let conflict = list(tx)?.into_iter().any(|r| {
        r.id != id
            && [r.original, r.replacement].iter().any(|v| {
                let key = v.to_lowercase();
                key == left || key == right
            })
    });
    if conflict {
        return Err("原词或替换词已被其他规则使用，包括已停用的规则".into());
    }
    if id == 0 {
        tx.execute(
            "INSERT INTO keyword_rules(original,replacement) VALUES(?,?)",
            [a, b],
        )?;
    } else if tx.execute(
        "UPDATE keyword_rules SET original=?,replacement=? WHERE id=?",
        params![a, b, id],
    )? == 0
    {
        return Err("该规则已删除".into());
    }
    Ok(())
}

pub(super) fn update(c: &Connection, id: i32, on: Option<bool>) -> Result<()> {
    let count = match on {
        Some(on) => c.execute(
            "UPDATE keyword_rules SET enabled=? WHERE id=?",
            params![on, id],
        )?,
        None => c.execute("DELETE FROM keyword_rules WHERE id=?", [id])?,
    };
    if count == 0 {
        return Err("该规则已删除".into());
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Rules {
    // Index both sides so re-reading already masked log entries is harmless.
    by_first: HashMap<char, Vec<(String, String, bool)>>,
}

// Keep offsets in the original text even when case conversion changes UTF-8 length.
fn prefix_len(input: &str, pattern: &str) -> Option<usize> {
    if pattern.is_ascii()
        && input
            .as_bytes()
            .get(..pattern.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(pattern.as_bytes()))
    {
        return Some(pattern.len());
    }
    let mut expected = pattern.chars();
    for (i, ch) in input.char_indices() {
        for lower in ch.to_lowercase() {
            if expected.next() != Some(lower) {
                return None;
            }
        }
        if expected.as_str().is_empty() {
            return Some(i + ch.len_utf8());
        }
    }
    None
}

impl Rules {
    fn insert(&mut self, from: &str, to: String, reverse: bool) -> Result<()> {
        let key = from.to_lowercase();
        let ch = key.chars().next().ok_or("关键词不能为空")?;
        let items = self.by_first.entry(ch).or_default();
        if items.iter().any(|(s, _, _)| *s == key) {
            return Err("关键词规则存在大小写冲突，请编辑或停用重复规则".into());
        }
        items.push((key, to, reverse));
        Ok(())
    }

    fn sort(&mut self) {
        for items in self.by_first.values_mut() {
            items.sort_by_key(|(from, _, _)| std::cmp::Reverse(from.len()));
        }
    }

    pub fn load(c: &Connection) -> Result<Self> {
        let mut rules = Self::default();
        if enabled(c)? {
            for r in list(c)?.into_iter().filter(|r| r.enabled) {
                rules.insert(&r.original, r.replacement.clone(), false)?;
                rules.insert(&r.replacement, r.original, true)?;
            }
            rules.sort();
        }
        Ok(rules)
    }

    pub fn active(&self) -> bool {
        !self.by_first.is_empty()
    }

    pub(super) fn for_analysis(c: &Connection, brand: &str) -> Result<Self> {
        let mut rules = Self::default();
        let mut seen = std::collections::HashSet::new();
        for r in list(c)? {
            if seen.insert(r.original.to_lowercase()) {
                rules.insert(&r.original, r.original.clone(), false)?;
            }
        }
        if brand.len() >= 2 && seen.insert(brand.to_lowercase()) {
            rules.insert(brand, brand.to_owned(), false)?;
        }
        rules.sort();
        Ok(rules)
    }

    pub(super) fn matches(&self, s: &str, mut hit: impl FnMut(usize, usize, &str, bool)) {
        let mut end = 0;
        for (i, ch) in s.char_indices() {
            if i < end {
                continue;
            }
            let first = ch.to_lowercase().next().unwrap_or(ch);
            let Some(items) = self.by_first.get(&first) else {
                continue;
            };
            for (from, to, direction) in items {
                if let Some(len) = prefix_len(&s[i..], from) {
                    end = i + len;
                    hit(i, end, to, *direction);
                    break;
                }
            }
        }
    }

    fn plain(&self, s: &str, reverse: bool, out: &mut String) {
        let mut end = 0;
        self.matches(s, |i, next, to, direction| {
            out.push_str(&s[end..i]);
            out.push_str(if direction == reverse {
                to
            } else {
                &s[i..next]
            });
            end = next;
        });
        out.push_str(&s[end..]);
    }

    fn text(&self, s: &str, reverse: bool) -> String {
        // Do not reinterpret URLs, virtual aliases, element references or markup.
        static PROTECTED: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r#"(?ism)^[ \t]*-[ \t]+[a-z]+[ \t]+["\[]|<script\b[^>]*>.*?</script\s*>|<style\b[^>]*>.*?</style\s*>|<!--.*?-->|</?[a-z][^>]*>|(?:[a-z][a-z0-9+.-]*:)?//[^\s"'<>]+|(?:v[0-9a-f]{16}\.)+invalid\b|127\.0\.0\.1:[0-9]+|(?:@|ref=)e[0-9]+\b|\bagent_browser_[a-z_]+\b"#
        ).unwrap()
        });
        let mut out = String::with_capacity(s.len());
        let mut end = 0;
        for m in PROTECTED.find_iter(s) {
            self.plain(&s[end..m.start()], reverse, &mut out);
            out.push_str(m.as_str());
            end = m.end();
        }
        self.plain(&s[end..], reverse, &mut out);
        out
    }
}

fn protected(key: &str) -> bool {
    matches!(
        key,
        "id" | "ref"
            | "role"
            | "type"
            | "tool"
            | "action"
            | "method"
            | "event"
            | "status"
            | "session"
            | "requestid"
            | "frameid"
            | "loaderid"
            | "tab"
            | "seq"
            | "task"
            | "key"
            | "locator"
            | "button"
            | "modifiers"
            | "selector"
            | "namespace"
            | "url"
            | "urls"
            | "origin"
            | "location"
            | "href"
            | "src"
            | "domain"
            | "host"
            | "hostname"
            | "referer"
            | "referrer"
            | "alloweddomains"
            | "proxy"
            | "file"
            | "filename"
            | "path"
            | "mimetype"
            | "encoding"
            | "base64"
            | "sha256"
            | "headers"
            | "requestheaders"
            | "responseheaders"
            | "headerstext"
            | "requestheaderstext"
            | "responseheaderstext"
            | "cookie"
            | "cookies"
            | "set-cookie"
            | "authorization"
            | "proxy-authorization"
            | "credentials"
            | "secret"
            | "apikey"
            | "pattern"
            | "urlpattern"
            | "function"
            | "script"
            | "scriptsource"
            | "expression"
            | "functiondeclaration"
            | "extraargs"
            | "commands"
            | "raw"
            | "_meta"
            | "protocol"
            | "user"
            | "username"
            | "seed"
            | "timezone"
            | "language"
            | "locale"
            | "ip"
            | "kernel"
            | "regex"
            | "resource"
            | "resourceid"
            | "targetid"
            | "executioncontextid"
            | "sessionid"
    ) || key.ends_with("token")
        || key.ends_with("password")
        || key.ends_with("secret")
        || key.ends_with("api_key")
}

pub(super) fn opaque_tool(name: &str) -> bool {
    name.starts_with("agent_browser_cookies_")
        || name.starts_with("agent_browser_auth_")
        || name.starts_with("agent_browser_storage_")
        || matches!(
            name,
            "agent_browser_set_credentials" | "agent_browser_set_headers"
        )
}

impl Rules {
    pub fn apply(&self, value: &mut Value, reverse: bool) -> Result<()> {
        if self.active() {
            self.visit(value, "", reverse, 0)?;
        }
        Ok(())
    }

    fn visit(&self, value: &mut Value, key: &str, reverse: bool, depth: usize) -> Result<()> {
        if depth > 128 {
            return Err("关键词替换数据嵌套过深".into());
        }
        match value {
            Value::Array(items) => {
                for item in items {
                    self.visit(item, key, reverse, depth + 1)?;
                }
            }
            Value::Object(map) => {
                if map
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|s| matches!(s, "image" | "audio" | "password"))
                    || map
                        .get("tool")
                        .or_else(|| map.get("event"))
                        .and_then(Value::as_str)
                        .is_some_and(opaque_tool)
                    || (map.contains_key("arguments")
                        && map
                            .get("name")
                            .and_then(Value::as_str)
                            .is_some_and(opaque_tool))
                    || (map.contains_key("domain")
                        && map.contains_key("name")
                        && map.contains_key("value"))
                {
                    return Ok(());
                }
                let mime = map
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let encoded = map.get("encoding").is_some_and(|v| v == "base64")
                    || map.get("base64Encoded") == Some(&Value::Bool(true));
                let structural_value = map
                    .get("locator")
                    .and_then(Value::as_str)
                    .is_some_and(|s| matches!(s, "role" | "testid" | "first" | "last" | "nth"))
                    || map
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|s| protected(&s.to_ascii_lowercase()));
                let step = map.contains_key("arguments")
                    || map.contains_key("steps")
                    || map
                        .get("action")
                        .and_then(Value::as_str)
                        .is_some_and(|a| matches!(a, "flow_save" | "replay" | "task_start"));
                let sensitive = map
                    .get("selector")
                    .and_then(Value::as_str)
                    .is_some_and(|s| {
                        let selector = s.to_ascii_lowercase();
                        ["password", "token", "secret"]
                            .iter()
                            .any(|word| selector.contains(*word))
                    });
                for (field, child) in map {
                    let field = field.to_ascii_lowercase();
                    if protected(&field)
                        || (structural_value && field == "value")
                        || (step && field == "name")
                        || (field == "state" && child.is_string())
                        || (sensitive && matches!(field.as_str(), "value" | "text"))
                    {
                        continue;
                    }
                    if matches!(
                        field.as_str(),
                        "body" | "text" | "postdata" | "responsebody" | "requestbody"
                    ) && (mime.is_some() || encoded)
                        && child.is_string()
                    {
                        let raw = child.as_str().unwrap();
                        let bytes = if encoded {
                            STANDARD.decode(raw)?
                        } else {
                            raw.as_bytes().to_vec()
                        };
                        if let Some(updated) = self.nested_body(
                            mime.as_deref().unwrap_or_default(),
                            &bytes,
                            reverse,
                            depth + 1,
                        )? {
                            *child = Value::String(if encoded {
                                STANDARD.encode(updated)
                            } else {
                                String::from_utf8(updated)?
                            });
                        }
                    } else {
                        self.visit(child, &field, reverse, depth + 1)?;
                    }
                }
            }
            Value::String(s) => *s = self.string(s, key, reverse, depth + 1)?,
            _ => {}
        }
        Ok(())
    }

    fn string(&self, s: &str, key: &str, reverse: bool, depth: usize) -> Result<String> {
        if depth > 128 {
            return Err("关键词替换数据嵌套过深".into());
        }
        let (main, warning) = s
            .split_once("\n\nwarning: Chrome ")
            .map_or((s, ""), |(main, _)| (main, &s[main.len()..]));
        if main.trim_start().starts_with(['{', '[', '"']) {
            if let Ok(mut json) = serde_json::from_str::<Value>(main) {
                self.visit(&mut json, "", reverse, depth)?;
                let mut result = json_strings(main, &json)?;
                result.push_str(warning);
                return Ok(result);
            }
        }
        if matches!(key, "postdata" | "body" | "requestbody" | "responsebody")
            && mapping::looks_form(s)
        {
            return self.form(s, reverse, depth);
        }
        Ok(self.text(s, reverse))
    }

    fn form(&self, s: &str, reverse: bool, depth: usize) -> Result<String> {
        let mut parts = Vec::new();
        for part in s.split('&') {
            let Some((key, raw)) = part.split_once('=') else {
                parts.push(part.to_string());
                continue;
            };
            if protected(&urlencoding::decode(key)?.to_ascii_lowercase()) {
                parts.push(part.to_string());
                continue;
            }
            let input = raw.replace('+', " ");
            let decoded = urlencoding::decode(&input)?;
            let changed = self.string(&decoded, "", reverse, depth + 1)?;
            if changed == decoded {
                parts.push(part.to_string());
            } else {
                let mut encoded = urlencoding::encode(&changed).into_owned();
                if raw.contains('+') {
                    encoded = encoded.replace("%20", "+");
                }
                parts.push(format!("{key}={encoded}"));
            }
        }
        Ok(parts.join("&"))
    }

    pub fn body(&self, mime: &str, bytes: &[u8], reverse: bool) -> Result<Option<Vec<u8>>> {
        self.nested_body(mime, bytes, reverse, 0)
    }

    fn nested_body(
        &self,
        mime: &str,
        bytes: &[u8],
        reverse: bool,
        depth: usize,
    ) -> Result<Option<Vec<u8>>> {
        if !self.active() || !mapping::structured_mime(mime) {
            return Ok(None);
        }
        let Ok(s) = std::str::from_utf8(bytes) else {
            return Ok(None);
        };
        let changed = if mime
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("application/x-www-form-urlencoded")
            || mapping::looks_form(s)
        {
            self.form(s, reverse, depth)?
        } else if let Ok(mut json) = serde_json::from_str::<Value>(s) {
            self.visit(&mut json, "", reverse, depth)?;
            json_strings(s, &json)?
        } else {
            return Ok(None);
        };
        Ok((changed != s).then(|| changed.into_bytes()))
    }
}

// Reuse the validated document's layout. Only value strings may change, never
// member names, number spelling, whitespace, or the order of object members.
fn json_strings(raw: &str, value: &Value) -> Result<String> {
    static TOKENS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""(?:[^"\\]|\\.)*"|[{}\[\],]"#).unwrap());
    let mut parents: Vec<(&Value, usize)> = Vec::new();
    let mut current = value;
    let mut result = String::with_capacity(raw.len());
    let mut end = 0;
    for m in TOKENS.find_iter(raw) {
        match m.as_str() {
            "{" | "[" => {
                parents.push((current, 0));
                if current.is_array() {
                    current = &current[0];
                }
            }
            "}" | "]" => current = parents.pop().unwrap().0,
            "," => {
                if let Some((parent, index)) = parents.last_mut() {
                    if parent.is_array() {
                        *index += 1;
                        let array = *parent;
                        current = &array[*index];
                    }
                }
            }
            token if raw[m.end()..].trim_start().starts_with(':') => {
                let key: String = serde_json::from_str(token)?;
                let object = parents.last().unwrap().0;
                current = &object[key.as_str()];
            }
            token => {
                if let Some(text) = current.as_str() {
                    if text != serde_json::from_str::<String>(token)? {
                        result.push_str(&raw[end..m.start()]);
                        result.push_str(&serde_json::to_string(text)?);
                        end = m.end();
                    }
                }
            }
        }
    }
    result.push_str(&raw[end..]);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_rule_lifecycle() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        c.execute_batch(SCHEMA)?;
        c.execute_batch(mapping::SCHEMA)?;
        save(&mut c, 0, " Cloud ", " 星云 ")?;
        assert!(!Rules::load(&c)?.active());
        set_enabled(&c, true)?;
        assert!(!mapping::enabled(&c)?);
        let id = list(&c)?[0].id;
        update(&c, id, Some(false))?;
        for (a, b) in [
            ("", "X"),
            ("A", "a"),
            ("CLOUD", "X"),
            ("X", "cloud"),
            ("Cloud", "X"),
            ("X", "星云"),
            ("星云", "X"),
            ("X", "Cloud"),
        ] {
            assert!(save(&mut c, 0, a, b).is_err());
        }
        save(&mut c, id, "Cloud", "云端")?;
        assert!(!Rules::load(&c)?.active());
        update(&c, id, Some(true))?;
        let filters = mapping::Filters::load(&c)?;
        for env in [100001, 100002] {
            let mut value = json!({"text":"Cloud"});
            filters.outbound(&c, env, &mut value)?;
            assert_eq!(value["text"], "云端");
            filters.inbound(&c, env, &mut value)?;
            assert_eq!(value["text"], "Cloud");
        }
        set_enabled(&c, false)?;
        assert_eq!(list(&c)?.len(), 1);
        update(&c, id, None)?;
        assert!(list(&c)?.is_empty());
        Ok(())
    }

    #[test]
    fn keyword_round_trip() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        c.execute_batch(SCHEMA)?;
        save(&mut c, 0, "Cloud", "星云")?;
        save(&mut c, 0, "Cloud Pro", "星云专业版")?;
        save(&mut c, 0, "AI", "Cloud AI")?;
        save(&mut c, 0, "link", "链接")?;
        set_enabled(&c, true)?;
        let rules = Rules::load(&c)?;
        let raw = json!({
            "Cloud":"Cloud Pro，Cloud! OpenAI AI AI_2 Cloudy cloud",
            "script":"Cloud", "password":"AI", "session":"Cloud",
            "url":"https://example.org/Cloud", "selector":"#Cloud",
            "text":"- link \"Cloud\" [ref=e1] https://example.org/AI",
            "nested":r#"{ "Cloud": [1.00, "Cloud", {"token":"AI"}] }"#
        });
        let mut view = raw.clone();
        rules.apply(&mut view, false)?;
        assert_eq!(
            view["Cloud"],
            "星云专业版，星云! OpenCloud AI Cloud AI Cloud AI_2 星云y 星云"
        );
        assert_eq!(
            view["text"],
            "- link \"星云\" [ref=e1] https://example.org/AI"
        );
        assert_eq!(
            view["nested"],
            r#"{ "Cloud": [1.00, "星云", {"token":"AI"}] }"#
        );
        for field in ["script", "password", "session", "url", "selector"] {
            assert_eq!(view[field], raw[field]);
        }
        let masked = view.clone();
        rules.apply(&mut view, false)?;
        assert_eq!(view, masked);
        rules.apply(&mut view, true)?;
        let mut canonical = raw;
        canonical["Cloud"] = json!("Cloud Pro，Cloud! OpenAI AI AI_2 Cloudy Cloud");
        assert_eq!(view, canonical);
        assert_eq!(
            rules.text("myCLOUDpro CLOUD PRO", false),
            "my星云pro 星云专业版"
        );
        assert_eq!(
            rules.text("my星云pro 星云专业版", true),
            "myCloudpro Cloud Pro"
        );
        let form = b"title=Cloud%20Pro&token=AI";
        let mime = "application/x-www-form-urlencoded";
        let masked = rules.body(mime, form, false)?.unwrap();
        assert_eq!(rules.body(mime, &masked, true)?.unwrap().as_slice(), form);
        assert!(rules.body("image/png", form, false)?.is_none());
        Ok(())
    }
}
