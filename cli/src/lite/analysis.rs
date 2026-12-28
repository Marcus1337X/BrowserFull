//! GUI-only analysis of rendered HTML documents in a disposable browser.
use super::*;
use crate::native::{
    browser::{BrowserManager, WaitUntil},
    cdp::chrome::LaunchOptions,
};
use std::{collections::HashMap, time::Duration};
use tokio::{
    sync::oneshot,
    time::{sleep, timeout},
};
use url::Url;

#[derive(Default)]
pub(super) struct Report {
    pub pages: HashMap<String, i32>,
    pub terms: Vec<(String, i32, bool)>,
    pub host: String,
    pub limited: bool,
}

pub(super) fn base(host: &str) -> &str {
    psl::domain_str(host).unwrap_or(host)
}

fn address(s: &str) -> Result<Url> {
    let s = s.trim();
    let raw = if s.contains("://") {
        s.to_owned()
    } else {
        format!("https://{s}")
    };
    let url = Url::parse(&raw).map_err(|_| "请填写有效网址")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
    {
        return Err("请使用不含登录信息的 HTTP 或 HTTPS 网址".into());
    }
    Ok(url)
}

pub(super) fn run(
    input: &str,
    mut cancel: oneshot::Receiver<()>,
    progress: impl Fn(i32, &'static str),
) -> Result<Report> {
    let url = address(input)?;
    let mut c = db(&root())?;
    let slot = provision::Slot::reserve(&mut c, false)?;
    let mut cfg = json!({"kernel":bundle::VERSION,"mode":"random"});
    validate_config(&c, &mut cfg)?;
    let options = LaunchOptions {
        executable_path: Some(
            root()
                .join(kernel_path(&c, bundle::VERSION)?)
                .to_string_lossy()
                .into_owned(),
        ),
        args: runtime::launch_flags(bundle::VERSION, &cfg)?,
        ..Default::default()
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut browser = BrowserManager::launch(options, None)
            .await
            .map_err(|_| "临时浏览器启动失败")?;
        let result = tokio::select! {
            biased;
            _=&mut cancel=>Err("分析已取消".into()),
            _=tokio::time::sleep_until(deadline)=>Err("分析超时，请检查网址或网络后重试".into()),
            r=collect(&mut browser,&url,&progress)=>r,
        };
        progress(96, "正在清理临时环境");
        if !matches!(
            timeout(Duration::from_secs(8), browser.close()).await,
            Ok(Ok(()))
        ) {
            browser
                .kill_and_reap()
                .await
                .map_err(|_| "临时浏览器未能退出")?;
        }
        result
    });
    slot.release(&c)?;
    result
}

async fn evaluate(b: &BrowserManager, sid: &str, expression: &str) -> Result<Value> {
    let response = b
        .client
        .send_command(
            "Runtime.evaluate",
            Some(json!({
                "expression":expression,"returnByValue":true
            })),
            Some(sid),
        )
        .await?;
    response["result"]
        .get("value")
        .cloned()
        .ok_or_else(|| "页面内容暂时不可用".into())
}

// Read the current document once, not every scroll sample. Ignore empty frames,
// failed navigations, downloads and Chromium's image/PDF viewer documents.
const DOCUMENT: &str = r#"(()=>{
 const status=performance.getEntriesByType('navigation')[0]?.responseStatus;
 if(!(status>=200 && status<300) || !/^https?:$/.test(location.protocol) ||
    !['text/html','application/xhtml+xml'].includes(document.contentType) || !document.body) return null;
 const text=document.body.innerText.trim();
 if(!text && ![...document.images,...document.querySelectorAll('canvas,video,svg')].some(e=>e.clientWidth>1 && e.clientHeight>1 && e.checkVisibility())) return null;
 return {host:location.hostname,text:document.title+'\n'+text.slice(0,500000),limited:text.length>500000};
})()"#;

async fn collect(
    b: &mut BrowserManager,
    url: &Url,
    progress: &impl Fn(i32, &'static str),
) -> Result<Report> {
    progress(14, "正在打开页面");
    b.client
        .send_command(
            "Browser.setDownloadBehavior",
            Some(json!({"behavior":"deny"})),
            None,
        )
        .await?;
    b.navigate(url.as_str(), WaitUntil::DomContentLoaded, 30000)
        .await
        .map_err(|_| "页面加载失败，请检查网址和网络")?;
    let sid = b.active_session_id()?;
    let mut last = Value::Null;
    let mut stable = 0;
    for i in 0..24 {
        progress(25 + i * 2, "正在滚动页面，等待内容稳定");
        sleep(Duration::from_millis(650)).await;
        let sample=evaluate(b,sid,r#"(()=>{
          window.scrollBy({top:Math.max(400,innerHeight*.9),behavior:'instant'});
          return [scrollY,document.documentElement.scrollHeight,document.body?.innerText.length,document.readyState];
        })()"#).await?;
        stable = if sample == last && sample[3] == "complete" {
            stable + 1
        } else {
            0
        };
        last = sample;
        if stable >= 3 {
            break;
        }
    }
    progress(76, "正在核对实际显示的页面");
    let mut report = Report::default();
    let mut counts = HashMap::new();
    let tree = b
        .client
        .send_command_no_params("Page.getFrameTree", Some(sid))
        .await?;
    let world = b
        .client
        .send_command(
            "Page.createIsolatedWorld",
            Some(json!({"frameId":tree["frameTree"]["frame"]["id"]})),
            Some(sid),
        )
        .await?;
    let data = b
        .client
        .send_command(
            "Runtime.evaluate",
            Some(json!({
                "expression":DOCUMENT,"contextId":world["executionContextId"],"returnByValue":true
            })),
            Some(sid),
        )
        .await?;
    let main = &data["result"]["value"];
    report.host = main["host"]
        .as_str()
        .ok_or("未加载到有效网页，可能为空白页、错误页或非 HTML 文件")?
        .to_owned();
    add_page(&mut report, &mut counts, main);
    let mut frames = Vec::new();
    child_frames(&tree["frameTree"], &mut frames);
    // Chromium exposes cross-site frames as separate iframe targets.
    let targets = b
        .client
        .send_command_no_params("Target.getTargets", None)
        .await?;
    for t in targets["targetInfos"].as_array().into_iter().flatten() {
        if t["type"] == "iframe" {
            if let Some(id) = t["targetId"].as_str() {
                frames.push(id.to_owned());
            }
        }
    }
    frames.sort();
    frames.dedup();
    report.limited |= frames.len() > 64;
    for frame in frames.iter().take(64) {
        match frame_document(b, sid, frame).await {
            Ok(doc) => add_page(&mut report, &mut counts, &doc),
            Err(_) => report.limited = true,
        }
    }
    progress(88, "正在整理原词和短语");
    let brand_name = base(&report.host)
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    for (word, count) in counts {
        let lower = word.to_ascii_lowercase();
        let brand = brand_name.len() >= 2 && lower.contains(&brand_name);
        if brand || count >= 2 {
            report.terms.push((word, count, brand));
        }
    }
    report
        .terms
        .sort_by(|a, b| b.2.cmp(&a.2).then(b.1.cmp(&a.1)).then(a.0.cmp(&b.0)));
    report.limited |= report.terms.len() > 500;
    report.terms.truncate(500);
    Ok(report)
}

fn child_frames(node: &Value, frames: &mut Vec<String>) {
    for item in node["childFrames"].as_array().into_iter().flatten() {
        if let Some(id) = item["frame"]["id"].as_str() {
            frames.push(id.to_owned());
        }
        child_frames(item, frames);
    }
}

async fn frame_document(b: &BrowserManager, sid: &str, id: &str) -> Result<Value> {
    let owner = b
        .client
        .send_command("DOM.getFrameOwner", Some(json!({"frameId":id})), Some(sid))
        .await?;
    let node = owner["backendNodeId"].as_i64().ok_or("内嵌页面已切换")?;
    let obj = b
        .client
        .send_command(
            "DOM.resolveNode",
            Some(json!({"backendNodeId":node})),
            Some(sid),
        )
        .await?;
    let visible=b.client.send_command("Runtime.callFunctionOn",Some(json!({
        "objectId":obj["object"]["objectId"],
        "functionDeclaration":"function(){return this.clientWidth>1 && this.clientHeight>1 && this.checkVisibility({opacityProperty:true,visibilityProperty:true})}",
        "returnByValue":true
    })),Some(sid)).await?;
    if visible["result"]["value"] != true {
        return Ok(Value::Null);
    }
    let context = b
        .client
        .send_command(
            "Page.createIsolatedWorld",
            Some(json!({"frameId":id})),
            Some(sid),
        )
        .await;
    match context {
        Ok(world) => {
            let doc=b.client.send_command("Runtime.evaluate",Some(json!({
                "expression":DOCUMENT,"contextId":world["executionContextId"],"returnByValue":true
            })),Some(sid)).await?;
            Ok(doc["result"]["value"].clone())
        }
        Err(_) => {
            let target = b
                .client
                .send_command(
                    "Target.attachToTarget",
                    Some(json!({"targetId":id,"flatten":true})),
                    None,
                )
                .await?;
            evaluate(
                b,
                target["sessionId"].as_str().ok_or("内嵌页不可用")?,
                DOCUMENT,
            )
            .await
        }
    }
}

fn add_page(report: &mut Report, counts: &mut HashMap<String, i32>, doc: &Value) {
    let (Some(host), Some(text)) = (doc["host"].as_str(), doc["text"].as_str()) else {
        return;
    };
    *report.pages.entry(host.to_owned()).or_default() += 1;
    report.limited |= doc["limited"] == true;
    static TOKEN: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| {
        regex_lite::Regex::new(r"[a-zA-Z0-9]+(?:['-][a-zA-Z0-9]+)*").unwrap()
    });
    let mut prior: Vec<&str> = Vec::new();
    let mut end = 0;
    for m in TOKEN.find_iter(text) {
        let token = m.as_str();
        if &text[end..m.start()] != " " {
            prior.clear();
        }
        end = m.end();
        if token.len() > 40
            || !token.bytes().any(|b| b.is_ascii_alphabetic())
            || token.bytes().filter(u8::is_ascii_digit).count() > 4
        {
            prior.clear();
            continue;
        }
        if !common(token) {
            for len in 0..=prior.len() {
                let start = prior.len() - len;
                if len > 0 && common(prior[start]) {
                    continue;
                }
                let key = if len == 0 {
                    token.to_owned()
                } else {
                    format!("{} {token}", prior[start..].join(" "))
                };
                if counts.len() >= 50000 && !counts.contains_key(&key) {
                    report.limited = true;
                    continue;
                }
                *counts.entry(key).or_default() += 1;
            }
        }
        if prior.len() == 2 {
            prior.remove(0);
        }
        prior.push(token);
    }
}

fn common(s: &str) -> bool {
    s.len() < 2
        || matches!(
            s.to_ascii_lowercase().as_str(),
            "about"
                | "all"
                | "also"
                | "an"
                | "and"
                | "any"
                | "are"
                | "as"
                | "at"
                | "be"
                | "been"
                | "but"
                | "by"
                | "can"
                | "could"
                | "do"
                | "does"
                | "for"
                | "from"
                | "had"
                | "has"
                | "have"
                | "he"
                | "her"
                | "his"
                | "how"
                | "if"
                | "in"
                | "into"
                | "is"
                | "it"
                | "its"
                | "may"
                | "me"
                | "more"
                | "my"
                | "no"
                | "not"
                | "of"
                | "on"
                | "or"
                | "our"
                | "out"
                | "she"
                | "so"
                | "some"
                | "than"
                | "that"
                | "the"
                | "their"
                | "them"
                | "these"
                | "they"
                | "this"
                | "to"
                | "up"
                | "us"
                | "was"
                | "we"
                | "were"
                | "what"
                | "when"
                | "where"
                | "which"
                | "who"
                | "will"
                | "with"
                | "would"
                | "you"
                | "your"
        )
}
