//! Global keyword substitutions on tool copies. No rules are sent to the browser.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use regex_lite::Regex;
use std::{collections::HashMap, sync::LazyLock};

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS keyword_settings(id INTEGER PRIMARY KEY CHECK(id=1));
CREATE TABLE IF NOT EXISTS keyword_url_forms(
    id INTEGER PRIMARY KEY AUTOINCREMENT, rule_id INTEGER NOT NULL, raw TEXT NOT NULL, UNIQUE(rule_id,raw)
);
CREATE TABLE IF NOT EXISTS keyword_rules(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    original TEXT NOT NULL UNIQUE CHECK(length(trim(original))>0),
    replacement TEXT NOT NULL UNIQUE CHECK(length(trim(replacement))>0 AND replacement<>original),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1))
);
CREATE TRIGGER IF NOT EXISTS remove_keyword_forms AFTER DELETE ON keyword_rules
BEGIN DELETE FROM keyword_url_forms WHERE rule_id=OLD.id; END;
CREATE TRIGGER IF NOT EXISTS reset_keyword_forms AFTER UPDATE OF original,replacement ON keyword_rules
WHEN NEW.original<>OLD.original OR NEW.replacement<>OLD.replacement
BEGIN DELETE FROM keyword_url_forms WHERE rule_id=OLD.id; END;";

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
    let (a, b) = (original.trim(), replacement.trim());
    if a.is_empty() || b.is_empty() {
        return Err("请填写原词和替换词".into());
    }
    let left = a.to_lowercase();
    let right = b.to_lowercase();
    if left == right {
        return Err("原词与替换词不能相同".into());
    }
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let conflict = list(&tx)?.into_iter().any(|r| {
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
    tx.commit()?;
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
    by_first: HashMap<char, Vec<(String, String, bool, i32)>>,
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
    fn insert(&mut self, from: &str, to: String, reverse: bool, id: i32) -> Result<()> {
        let key = from.to_lowercase();
        let ch = key.chars().next().ok_or("关键词不能为空")?;
        let items = self.by_first.entry(ch).or_default();
        if items.iter().any(|(s, _, _, _)| *s == key) {
            return Err("关键词规则存在大小写冲突，请编辑或停用重复规则".into());
        }
        items.push((key, to, reverse, id));
        Ok(())
    }

    fn sort(&mut self) {
        for items in self.by_first.values_mut() {
            items.sort_by_key(|(from, _, _, _)| std::cmp::Reverse(from.len()));
        }
    }

    pub fn load(c: &Connection) -> Result<Self> {
        let mut rules = Self::default();
        if enabled(c)? {
            for r in list(c)?.into_iter().filter(|r| r.enabled) {
                rules.insert(&r.original, r.replacement.clone(), false, r.id)?;
                rules.insert(&r.replacement, r.original, true, r.id)?;
            }
            rules.sort();
        }
        Ok(rules)
    }

    pub fn active(&self) -> bool {
        !self.by_first.is_empty()
    }

    fn matches(&self, s: &str, mut hit: impl FnMut(usize, usize, &str, bool, i32)) {
        let mut end = 0;
        for (i, ch) in s.char_indices() {
            if i < end {
                continue;
            }
            let first = ch.to_lowercase().next().unwrap_or(ch);
            let Some(items) = self.by_first.get(&first) else {
                continue;
            };
            for (from, to, direction, id) in items {
                if let Some(len) = prefix_len(&s[i..], from) {
                    end = i + len;
                    hit(i, end, to, *direction, *id);
                    break;
                }
            }
        }
    }

    fn plain(&self, s: &str, reverse: bool, out: &mut String) {
        let mut end = 0;
        self.matches(s, |i, next, to, direction, _| {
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

    pub(super) fn view<'a>(&'a self, c: &'a Connection) -> View<'a> {
        View { rules: self, c }
    }
}

pub(super) struct View<'a> {
    rules: &'a Rules,
    c: &'a Connection,
}

impl View<'_> {
    fn url_field(&self, value: &mut Value, reverse: bool) -> Result<()> {
        match value {
            Value::String(url) => *url = self.query(url, reverse)?,
            Value::Array(items) => {
                for item in items {
                    self.url_field(item, reverse)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn query(&self, url: &str, reverse: bool) -> Result<String> {
        let (before, fragment) = url.split_at(url.find('#').unwrap_or(url.len()));
        let Some((prefix, query)) = before.split_once('?') else {
            return Ok(url.to_owned());
        };
        let mut result = format!("{prefix}?");
        for (i, part) in query.split('&').enumerate() {
            if i != 0 {
                result.push('&');
            }
            let Some((key, value)) = part.split_once('=') else {
                result.push_str(part);
                continue;
            };
            result.push_str(key);
            result.push('=');
            let Ok(name) = urlencoding::decode(key) else {
                result.push_str(value);
                continue;
            };
            let name = name.to_ascii_lowercase();
            let name = name.strip_prefix("amp;").unwrap_or(&name);
            if name.ends_with("token")
                || name.ends_with("secret")
                || name.ends_with("password")
                || matches!(
                    name,
                    "authorization" | "cookie" | "api_key" | "apikey" | "signature" | "sig"
                )
            {
                result.push_str(value);
            } else {
                result.push_str(&self.query_value(value, reverse)?);
            }
        }
        result.push_str(fragment);
        Ok(result)
    }

    // Only index the spelling of the matched keyword, never the URL or the
    // surrounding parameter. Preserve original escapes and unrelated bytes.
    fn query_value(&self, raw: &str, reverse: bool) -> Result<String> {
        let input = raw.replace('+', " ");
        let Ok(decoded) = urlencoding::decode(&input) else {
            return Ok(raw.to_owned());
        };
        if decoded.contains("://") || decoded.starts_with("//") {
            return Ok(raw.to_owned());
        }
        let mut hits = Vec::new();
        self.rules
            .matches(&decoded, |start, end, to, direction, rule_id| {
                hits.push((start, end, to.to_owned(), direction, rule_id));
            });
        if hits.is_empty() {
            return Ok(raw.to_owned());
        }
        let mut out = String::new();
        let mut cursor = 0;
        let mut offset = 0;
        let mut index = 0;
        let bytes = raw.as_bytes();
        for (start, end, to, direction, rule_id) in hits {
            let mut bounds = [0, 0];
            for (pos, target) in [start, end].into_iter().enumerate() {
                while index < target {
                    offset += if bytes[offset] == b'%'
                        && bytes
                            .get(offset + 1..offset + 3)
                            .is_some_and(|b| b.iter().all(u8::is_ascii_hexdigit))
                    {
                        3
                    } else {
                        1
                    };
                    index += 1;
                }
                bounds[pos] = offset;
            }
            let [a, b] = bounds;
            if a < cursor {
                continue;
            }
            let suffix = raw[b..]
                .strip_prefix('~')
                .and_then(|s| s.split_once('~'))
                .and_then(|(id, _)| id.parse::<i64>().ok().map(|n| (n, id.len() + 2)));
            if direction {
                if let Some((id, size)) = suffix {
                    let original: Option<String> = self
                        .c
                        .query_row(
                            "SELECT raw FROM keyword_url_forms WHERE id=? AND rule_id=?",
                            params![id, rule_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(form) = original {
                        let unescaped = form.replace('+', " ");
                        if urlencoding::decode(&unescaped)?.to_lowercase() == to.to_lowercase() {
                            out.push_str(&raw[cursor..a]);
                            if reverse {
                                out.push_str(&form);
                            } else {
                                out.push_str(&raw[a..b + size]);
                            }
                            cursor = b + size;
                            continue;
                        }
                    }
                }
            }
            if direction != reverse {
                continue;
            }
            out.push_str(&raw[cursor..a]);
            out.push_str(&urlencoding::encode(&to));
            if !reverse {
                let form = &raw[a..b];
                let id: i64 = match self
                    .c
                    .query_row(
                        "SELECT id FROM keyword_url_forms WHERE rule_id=? AND raw=?",
                        params![rule_id, form],
                        |r| r.get(0),
                    )
                    .optional()?
                {
                    Some(id) => id,
                    None => {
                        self.c.execute(
                            "INSERT INTO keyword_url_forms(rule_id,raw) VALUES(?,?)",
                            params![rule_id, form],
                        )?;
                        self.c.last_insert_rowid()
                    }
                };
                out.push_str(&format!("~{id}~"));
            }
            cursor = b;
        }
        out.push_str(&raw[cursor..]);
        Ok(out)
    }

    fn text(&self, s: &str, reverse: bool) -> Result<String> {
        static PROTECTED: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r#"(?ism)^[ \t]*-[ \t]+[a-z]+[ \t]+["\[]|<script\b[^>]*>.*?</script\s*>|<style\b[^>]*>.*?</style\s*>|<!--.*?-->|</?[a-z][^>]*>|(?:[a-z][a-z0-9+.-]*:)?//[^\s"'<>]+|(?:v[0-9a-f]{16}\.)+invalid\b|127\.0\.0\.1:[0-9]+|(?:@|ref=)e[0-9]+\b|\bagent_browser_[a-z_]+\b"#
        ).unwrap()
        });
        let mut out = String::with_capacity(s.len());
        let mut end = 0;
        for m in PROTECTED.find_iter(s) {
            self.rules.plain(&s[end..m.start()], reverse, &mut out);
            let part = m.as_str();
            if part.starts_with("<!--")
                || part
                    .get(..7)
                    .is_some_and(|v| v.eq_ignore_ascii_case("<script"))
                || part
                    .get(..6)
                    .is_some_and(|v| v.eq_ignore_ascii_case("<style"))
            {
                out.push_str(part);
            } else if part.starts_with('<') {
                static ATTR: LazyLock<Regex> = LazyLock::new(|| {
                    Regex::new(
                        r#"(?i)\s(?:href|src|action|formaction)\s*=\s*(?:"([^"]*)"|'([^']*)')"#,
                    )
                    .unwrap()
                });
                let mut pos = 0;
                for attr in ATTR.captures_iter(part) {
                    let url = attr.get(1).or_else(|| attr.get(2)).unwrap();
                    out.push_str(&part[pos..url.start()]);
                    out.push_str(&self.query(url.as_str(), reverse)?);
                    pos = url.end();
                }
                out.push_str(&part[pos..]);
            } else if part.contains("//") {
                out.push_str(&self.query(part, reverse)?);
            } else {
                out.push_str(part);
            }
            end = m.end();
        }
        self.rules.plain(&s[end..], reverse, &mut out);
        Ok(out)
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

impl View<'_> {
    pub fn apply(&self, value: &mut Value, reverse: bool) -> Result<()> {
        if self.rules.active() {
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
                    if matches!(
                        field.as_str(),
                        "url"
                            | "urls"
                            | "href"
                            | "src"
                            | "location"
                            | "referer"
                            | "referrer"
                            | "documenturl"
                            | "requesturl"
                            | "responseurl"
                            | "redirecturl"
                    ) {
                        self.url_field(child, reverse)?;
                        continue;
                    }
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
        self.text(s, reverse)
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
        if !self.rules.active() || !mapping::structured_mime(mime) {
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
    fn query_round_trip() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        c.execute_batch(SCHEMA)?;
        save(&mut c, 0, "wikipedia", "百科星球")?;
        set_enabled(&c, true)?;
        let loaded = Rules::load(&c)?;
        let rules = loaded.view(&c);
        let url = "https://example.org/Wikipedia?appeal=SupportingWikipedia&id=org.wikipedia&raw=%57iKiPedia&token=Wikipedia&x=a+b#Wikipedia";
        let raw = json!({"url":url,"text":format!("- link [url={url}]")});
        let mut view = raw.clone();
        rules.apply(&mut view, false)?;
        let masked = view["url"].as_str().unwrap();
        assert!(masked.starts_with("https://example.org/Wikipedia?appeal=Supporting%"));
        assert!(masked.ends_with("&token=Wikipedia&x=a+b#Wikipedia"));
        assert_eq!(masked.matches('~').count(), 6);
        assert_eq!(view["text"], format!("- link [url={masked}]"));
        let once = view.clone();
        rules.apply(&mut view, false)?;
        assert_eq!(view, once);
        rules.apply(&mut view, true)?;
        assert_eq!(view, raw);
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
        let loaded = Rules::load(&c)?;
        let rules = loaded.view(&c);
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
            rules.text("myCLOUDpro CLOUD PRO", false)?,
            "my星云pro 星云专业版"
        );
        assert_eq!(
            rules.text("my星云pro 星云专业版", true)?,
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
