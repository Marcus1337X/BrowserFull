//! Read-only snapshots for the local monitor. No browser launch, input or recording.
use crate::native::cdp::client::CdpClient;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::net::TcpStream;
use tokio::sync::{watch, RwLock};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

pub(super) async fn serve(
    mut socket: WebSocketStream<TcpStream>,
    slot: Arc<RwLock<Option<Arc<CdpClient>>>>,
    active: Arc<RwLock<Option<String>>>,
    activity: Arc<super::IdleActivity>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut previous = String::new();
    let mut unchanged = false;
    let mut captured: Option<Instant> = None;
    let mut costly = false;
    loop {
        let request = tokio::select! {
            _ = shutdown.changed() => return,
            message = socket.next() => message,
        };
        let Some(Ok(Message::Text(size))) = request else {
            return;
        };
        let adaptive = size == "auto";
        if !adaptive && size != "small" {
            return;
        }
        // A cheap poll never touches the page or resets the daemon's idle timer.
        // A new command cancels idle backoff. Bound the active capture rate too.
        if let Some(last) = captured {
            let age = last.elapsed();
            let quiet = unchanged && activity.elapsed() >= age;
            let interval = if quiet {
                8
            } else if costly {
                4
            } else {
                3
            };
            if adaptive && age < Duration::from_secs(interval) {
                if socket.send(Message::Text("!".into())).await.is_err() {
                    return;
                }
                continue;
            }
        }
        let started = Instant::now();
        let frame = tokio::time::timeout(Duration::from_secs(4), async {
            let client = slot.read().await.clone()?;
            let sid = active.read().await.clone()?;
            let data = capture(&client, &sid).await?;
            if active.read().await.as_ref() != Some(&sid) {
                return None;
            }
            let current = slot.read().await.clone()?;
            Arc::ptr_eq(&current, &client).then_some(data)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
        costly = started.elapsed() >= Duration::from_millis(350);
        captured = Some(Instant::now());
        unchanged = !frame.is_empty() && frame == previous;
        let reply = if adaptive && unchanged {
            "!".to_owned()
        } else {
            previous.clone_from(&frame);
            frame
        };
        if socket.send(Message::Text(reply)).await.is_err() {
            return;
        }
    }
}

fn clip(metrics: &Value) -> Option<Value> {
    let view = &metrics["cssVisualViewport"];
    let w = view["clientWidth"].as_f64()?;
    let h = view["clientHeight"].as_f64()?;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let (width, height) = (800.0, 450.0);
    Some(json!({
        "x": view["pageX"].as_f64()?, "y": view["pageY"].as_f64()?,
        "width": w, "height": h, "scale": (width / w).min(height / h).min(1.0)
    }))
}

async fn capture(client: &CdpClient, sid: &str) -> Option<String> {
    let metrics = client
        .send_command_no_params("Page.getLayoutMetrics", Some(sid))
        .await
        .ok()?;
    let params = json!({
        "format": "jpeg", "quality": 55,
        "fromSurface": true, "captureBeyondViewport": false,
        "optimizeForSpeed": true, "clip": clip(&metrics)?
    });
    let mut result = client
        .send_command("Page.captureScreenshot", Some(params), Some(sid))
        .await
        .ok()?;
    match result["data"].take() {
        Value::String(data) => Some(data),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_keeps_scroll_position_and_aspect_ratio() {
        let metrics = json!({"cssVisualViewport": {
            "pageX": 40, "pageY": 960, "clientWidth": 1600, "clientHeight": 900
        }});
        let small = clip(&metrics).unwrap();
        assert_eq!(small["x"], 40.0);
        assert_eq!(small["y"], 960.0);
        assert_eq!(small["scale"], 0.5);
        let tiny = json!({"cssVisualViewport": {
            "pageX": 0, "pageY": 0, "clientWidth": 640, "clientHeight": 360
        }});
        assert_eq!(clip(&tiny).unwrap()["scale"], 1.0);
        assert!(clip(&Value::Null).is_none());
    }
}
