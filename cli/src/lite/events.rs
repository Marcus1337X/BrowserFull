use super::*;
use crate::native::cdp::types::CdpEvent;
use sha2::Digest;
use std::io::{BufWriter, Write};

pub const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS tasks(env INTEGER PRIMARY KEY, name TEXT);
CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY,env INTEGER,task TEXT,at TEXT DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')),session TEXT,tab TEXT,request TEXT,event TEXT,url TEXT,method TEXT,resource TEXT,status INTEGER,details TEXT);
CREATE INDEX IF NOT EXISTS event_env ON events(env,seq);
CREATE INDEX IF NOT EXISTS event_request ON events(env,session,tab,request);
CREATE TABLE IF NOT EXISTS flows(env INTEGER,name TEXT,steps TEXT,PRIMARY KEY(env,name));
CREATE TABLE IF NOT EXISTS recording(env INTEGER PRIMARY KEY,enabled INTEGER);
CREATE TABLE IF NOT EXISTS recording_changes(env INTEGER,at_us INTEGER,enabled INTEGER,PRIMARY KEY(env,at_us));
CREATE TABLE IF NOT EXISTS logging_disabled(id INTEGER PRIMARY KEY CHECK(id=1));
CREATE TRIGGER IF NOT EXISTS skip_operation_log BEFORE INSERT ON log
 WHEN EXISTS(SELECT 1 FROM logging_disabled)
 BEGIN SELECT RAISE(IGNORE); END;
CREATE TRIGGER IF NOT EXISTS skip_browserfull_tool_event BEFORE INSERT ON events
 WHEN NEW.session IS NULL AND (NEW.event GLOB 'agent_browser_*' OR NEW.event='browserfull_debug')
 AND EXISTS(SELECT 1 FROM logging_disabled)
 BEGIN SELECT RAISE(IGNORE); END;
";

// Translate stored debug steps only. Live MCP calls use the new names.
pub(super) fn stored_step(mut tool: String, mut args: Value) -> Value {
    if tool == "browserlite_debug" {
        tool = "browserfull_debug".into();
        if let Some(method) = args["method"]
            .as_str()
            .and_then(|m| m.strip_prefix("BrowserLite."))
        {
            args["method"] = json!(format!("BrowserFull.{method}"));
        }
    }
    json!({"name":tool,"arguments":args})
}

pub(super) fn logging_disabled(c: &Connection) -> Result<bool> {
    Ok(
        c.query_row("SELECT EXISTS(SELECT 1 FROM logging_disabled)", [], |r| {
            r.get(0)
        })?,
    )
}

pub(super) fn set_logging_disabled(c: &Connection, disabled: bool) -> Result<()> {
    if disabled {
        c.execute("INSERT OR IGNORE INTO logging_disabled VALUES(1)", [])?;
    } else {
        c.execute("DELETE FROM logging_disabled", [])?;
    }
    Ok(())
}

pub fn record(c: &Connection, id: i64, session: &str, event: &CdpEvent) -> Result<()> {
    let mut details = if event.method == "Network.requestWillBeSent" {
        let mut m = serde_json::Map::new();
        for (k, v) in event.params.as_object().into_iter().flatten() {
            let val = if k == "request" {
                serde_json::from_str(&capture::metadata(v))?
            } else {
                v.clone()
            };
            m.insert(k.clone(), val);
        }
        Value::Object(m)
    } else {
        event.params.clone()
    };
    // The capture loop still needs the original headers and byte counts. Only
    // persist the event copy after registering newly observed origins.
    let filters = mapping::Filters::load(c)?;
    let tx = if filters.active() {
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        filters.outbound(&tx, id, &mut details)?;
        Some(tx)
    } else {
        None
    };
    let p = &details;
    c.execute(
        "INSERT INTO events(env,task,session,tab,request,event,url,method,resource,status,details)
    VALUES(?1,(SELECT name FROM tasks WHERE env=?1),?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            id,
            session,
            event.session_id,
            p["requestId"].as_str(),
            event.method,
            p["url"]
                .as_str()
                .or(p["request"]["url"].as_str())
                .or(p["response"]["url"].as_str()),
            p["request"]["method"].as_str(),
            p["type"].as_str(),
            p["response"]["status"].as_i64(),
            details.to_string()
        ],
    )?;
    if let Some(tx) = tx {
        tx.commit()?
    }
    Ok(())
}
pub fn tool(c: &Connection, id: i64, name: &str, args: &Value, result: &Value) -> Result<()> {
    let details = json!({"arguments":args,"result":result});
    c.execute("INSERT INTO events(env,task,event,details) VALUES(?1,(SELECT name FROM tasks WHERE env=?1),?2,?3)",params![id,name,details.to_string()])?;
    Ok(())
}

fn export_body(c: &Connection, dir: &Path, id: i64, seq: i64, formatted: bool) -> Result<Value> {
    type Record = (String, u64, Option<String>, bool, String);
    let (file, len, sha, complete, meta): Record = c.query_row(
        "SELECT file,bytes,sha256,complete,meta FROM bodies WHERE env=? AND seq=?",
        params![id, seq],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    let src = dir.join("bodies").join(file);
    let meta: Value = serde_json::from_str(&meta)?;
    let path = dir.join("exports").join(format!(
        "{}.{}",
        uuid::Uuid::new_v4(),
        if formatted { "json" } else { "bin" }
    ));
    let filters = mapping::Filters::load(c)?;
    let transformed = capture::mapped_body(c, id, &src, &meta, &filters, complete)?;
    let output = if formatted {
        let value: Value = match transformed.as_deref() {
            Some(bytes) => serde_json::from_slice(bytes)?,
            None => serde_json::from_reader(std::io::BufReader::new(fs::File::open(&src)?))?,
        };
        Some(serde_json::to_vec_pretty(&value)?)
    } else {
        transformed
    };
    let (len, sha) = if let Some(bytes) = output {
        fs::write(&path, &bytes)?;
        (
            bytes.len() as u64,
            Some(hex::encode(sha2::Sha256::digest(bytes))),
        )
    } else {
        fs::copy(src, &path)?;
        (len, sha)
    };
    Ok(json!({"path":path,"sourceBytes":len,"sha256":sha,"complete":complete}))
}

pub fn manage(c: &Connection, dir: &Path, id: i64, a: &Value) -> Result<Value> {
    let action = a["action"].as_str().ok_or("action required")?;
    let cfg = &a["config"];
    let name = || {
        a["name"]
            .as_str()
            .filter(|x| !x.is_empty())
            .ok_or("name required")
    };
    match action {
        "task_start" => {
            c.execute(
                "INSERT OR REPLACE INTO tasks VALUES(?,?)",
                params![id, name()?],
            )?;
            return Ok(json!({"task":name()?}));
        }
        "task_stop" => {
            c.execute("DELETE FROM tasks WHERE env=?", [id])?;
            return Ok(json!({"stopped":true}));
        }
        "flow_save" => {
            let steps = a["steps"].as_array().ok_or("steps required")?;
            let mut data = vec![];
            for n in steps {
                let (tool, args): (String, String) = c.query_row(
                    "SELECT tool,args FROM log WHERE seq=? AND id=? AND tool NOT IN ('browserfull','browserlite')",
                    params![n.as_i64().ok_or("invalid step")?, id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let step = stored_step(tool, serde_json::from_str(&args)?);
                crate::mcp::check_lite_call(step["name"].as_str().unwrap(), &step["arguments"])?;
                data.push(step);
            }
            let mut steps = json!(data);
            mapping::Filters::load(c)?.outbound(c, id, &mut steps)?;
            c.execute(
                "INSERT OR REPLACE INTO flows VALUES(?,?,?)",
                params![id, name()?, steps.to_string()],
            )?;
            return Ok(json!({"name":name()?,"steps":steps}));
        }
        "flows" => {
            return Ok(json!(rows(
                c,
                &format!(
                    "SELECT json_object('name',name,'steps',json(steps)) FROM flows WHERE env={id}"
                )
            )?))
        }
        "record_start" | "record_stop" => {
            let enabled = action == "record_start";
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_micros() as i64;
            c.execute("INSERT OR IGNORE INTO recording_changes SELECT env,0,enabled FROM recording WHERE env=?", [id])?;
            c.execute(
                "INSERT OR REPLACE INTO recording_changes VALUES(?,?,?)",
                params![id, now, enabled],
            )?;
            c.execute(
                "INSERT OR REPLACE INTO recording VALUES(?,?)",
                params![id, enabled],
            )?;
            return Ok(json!({"recording":enabled}));
        }
        "clear_records" => {
            if c.query_row("SELECT owner IS NOT NULL FROM env WHERE id=?", [id], |r| {
                r.get::<_, bool>(0)
            })? {
                return Err("close environment first".into());
            }
            let files = rows(
                c,
                &format!("SELECT json_quote(file) FROM bodies WHERE env={id}"),
            )?;
            for f in &files {
                let name = uuid::Uuid::parse_str(f.as_str().ok_or("invalid body")?)?;
                let path = dir.join("bodies").join(name.to_string());
                if path.exists() {
                    fs::remove_file(path)?
                }
            }
            c.execute("DELETE FROM bodies WHERE env=?", [id])?;
            c.execute("DELETE FROM events WHERE env=?", [id])?;
            c.execute("DELETE FROM recording_changes WHERE env=?", [id])?;
            return Ok(json!({"removed":files.len()}));
        }
        "body_export" => {
            fs::create_dir_all(dir.join("exports"))?;
            return export_body(
                c,
                dir,
                id,
                a["seq"].as_i64().ok_or("seq required")?,
                cfg["pretty"] == true,
            );
        }
        _ => {}
    }
    let pattern = cfg["regex"]
        .as_str()
        .map(regex_lite::Regex::new)
        .transpose()?;
    let export = action == "events_export";
    let filters = mapping::Filters::load(c)?;
    let limit = c.query_row("SELECT value FROM settings WHERE key='pageSize'", [], |r| {
        r.get::<_, usize>(0)
    })?;
    let mut stmt=c.prepare("SELECT json_object('seq',e.seq,'at',e.at,'task',e.task,'session',e.session,'tab',e.tab,'request',e.request,'event',e.event,'url',coalesce(e.url,q.url),'method',coalesce(e.method,q.method),'resource',coalesce(e.resource,q.resource),'status',coalesce(e.status,r.status,json_extract(r.details,'$.redirectResponse.status')),'details',json(e.details)) FROM events e
    LEFT JOIN events q ON q.seq=(SELECT max(seq) FROM events WHERE env=e.env AND session=e.session AND tab=e.tab AND request=e.request AND event='Network.requestWillBeSent' AND seq<=e.seq)
    LEFT JOIN events r ON r.seq=(SELECT min(seq) FROM events
      WHERE env=q.env AND session=q.session AND tab=q.tab AND request=q.request AND seq>q.seq
      AND event IN ('Network.responseReceived','Network.requestWillBeSent'))
    WHERE e.env=? AND e.seq>? ORDER BY e.seq")?;
    let iter = stmt.query_map(params![id, a["after"].as_i64().unwrap_or(0)], |r| {
        r.get::<_, String>(0)
    })?;
    let mut entries = Vec::new();
    let path = dir
        .join("exports")
        .join(format!("{}.json", uuid::Uuid::new_v4()));
    let mut output = if export {
        fs::create_dir_all(dir.join("exports"))?;
        let mut f = BufWriter::new(fs::File::create_new(&path)?);
        f.write_all(b"[")?;
        Some(f)
    } else {
        None
    };
    let mut count = 0;
    let mut errors = 0;
    for item in iter {
        let text = item?;
        let mut v: Value = serde_json::from_str(&text)?;
        filters.outbound(c, id, &mut v)?;
        let url = v["url"].as_str().unwrap_or_default();
        let at = v["at"].as_str().unwrap_or_default();
        if [
            "task", "session", "tab", "request", "event", "method", "resource", "status",
        ]
        .iter()
        .any(|&k| !cfg[k].is_null() && cfg[k] != v[k])
            || !url.contains(a["url"].as_str().unwrap_or_default())
            || pattern.as_ref().is_some_and(|re| !re.is_match(url))
            || cfg["from"].as_str().is_some_and(|s| at < s)
            || cfg["to"].as_str().is_some_and(|s| at > s)
        {
            continue;
        }
        if matches!(
            v["event"].as_str(),
            Some(
                "BrowserFull.pageException"
                    | "Runtime.exceptionThrown"
                    | "Network.loadingFailed"
                    | "Audits.issueAdded"
            )
        ) || v["details"]["result"]["isError"] == true
        {
            errors += 1;
        }
        if let Some(f) = output.as_mut() {
            if count > 0 {
                f.write_all(b",")?
            }
            if filters.active() {
                serde_json::to_writer(f, &v)?;
            } else {
                f.write_all(text.as_bytes())?;
            }
        } else {
            entries.push(v);
        }
        count += 1;
        if !export && count >= limit {
            break;
        }
    }
    if let Some(mut f) = output {
        f.write_all(b"]")?;
        f.flush()?;
        return Ok(json!({"file":path,"count":count,"errors":errors}));
    }
    Ok(json!({"entries":entries,"errors":errors,"after":entries.last().map(|x|&x["seq"])}))
}

#[cfg(test)]
mod mapping_tests {
    use super::*;

    #[test]
    fn flow_save_masks_steps_recorded_before_mapping_was_enabled() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut c = db(root.path())?;
        let id = 123456;
        register(&c, &json!({"name":"test"}), Some(id))?;
        let alias = mapping::assign(&mut c, "https://example.test")?;
        let args = json!({"url":"https://example.test/path"});
        c.execute(
            "INSERT INTO log(id,tool,args,result) VALUES(?,?,?,?)",
            params![id, "agent_browser_open", args.to_string(), "{}"],
        )?;
        mapping::set_enabled(&c, true)?;

        let saved = manage(
            &c,
            root.path(),
            id,
            &json!({"action":"flow_save","name":"saved","steps":[1]}),
        )?;
        let expected = format!("{alias}/path");
        assert_eq!(saved["steps"][0]["arguments"]["url"], expected);
        assert!(!saved.to_string().contains("example.test"));
        let stored: String = c.query_row(
            "SELECT steps FROM flows WHERE env=? AND name='saved'",
            [id],
            |row| row.get(0),
        )?;
        assert!(stored.contains(&expected));
        assert!(!stored.contains("example.test"));
        Ok(())
    }
}
