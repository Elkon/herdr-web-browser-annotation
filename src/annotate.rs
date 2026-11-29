//! Annotate mode over CDP: the user marks elements on the page and writes a note on each,
//! then the notes and a screenshot with numbered markers go to an agent.
//!
//! The page script (extension/annotate.js, shared with the extension) runs in an isolated
//! world, so the page's own scripts can't read or fake the notes. It runs on its own CDP
//! connection, so the live view keeps forwarding clicks and keys to the page meanwhile.

use crate::cdp::Cdp;
use crate::state::Config;
use crate::{R, agent, page};
use serde_json::{Value, json};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::thread::sleep;
use std::time::{Duration, Instant};

pub const ANNOTATE_JS: &str = include_str!("../extension/annotate.js");
const LIMIT: Duration = Duration::from_secs(30 * 60);

/// From the live view to a running annotation; dropping the sender cancels it.
pub enum Ctl {
    /// Send what's annotated so far (the view's button, pressed again).
    Send,
}

fn isolated_world(p: &mut page::Page) -> R<u64> {
    let sid = p.session.clone();
    let tree = p.cdp.call("Page.getFrameTree", json!({}), Some(&sid))?;
    let frame = tree.pointer("/frameTree/frame/id").and_then(Value::as_str).ok_or("page has no main frame")?.to_string();
    let w = p.cdp.call("Page.createIsolatedWorld", json!({ "frameId": frame, "worldName": "herdr-annotate" }), Some(&sid))?;
    w["executionContextId"].as_u64().ok_or_else(|| "could not create an isolated world".into())
}

fn eval_in(cdp: &mut Cdp, sid: &str, ctx: u64, expr: &str) -> R<u64> {
    cdp.send("Runtime.evaluate", json!({ "expression": expr, "contextId": ctx, "returnByValue": true, "userGesture": true }), Some(sid))
}

/// Run annotate mode in `tab` until the user sends or cancels. Returns a status line.
pub fn run(cfg: &Config, tab: &str, agent_flag: Option<&str>, ctl: Receiver<Ctl>) -> R<String> {
    let mut p = page::attach(cfg, tab)?;
    p.front_if_headed()?;
    let sid = p.session.clone();
    let ctx = isolated_world(&mut p)?;
    let id = p.cdp.send(
        "Runtime.evaluate",
        json!({ "expression": ANNOTATE_JS, "contextId": ctx, "returnByValue": true, "awaitPromise": true, "userGesture": true }),
        Some(&sid),
    )?;
    let started = Instant::now();
    let v = loop {
        match ctl.try_recv() {
            Ok(Ctl::Send) => drop(eval_in(&mut p.cdp, &sid, ctx, "globalThis.__hbAnn && globalThis.__hbAnn.send()")?),
            Err(TryRecvError::Disconnected) => {
                drop(eval_in(&mut p.cdp, &sid, ctx, "globalThis.__hbAnn && globalThis.__hbAnn.cancel()"));
                return Ok("annotation cancelled".into());
            }
            Err(TryRecvError::Empty) => {}
        }
        if started.elapsed() > LIMIT {
            drop(eval_in(&mut p.cdp, &sid, ctx, "globalThis.__hbAnn && globalThis.__hbAnn.cancel()"));
            return Err("annotation timed out".into());
        }
        let Some(m) = p.cdp.next_message(Duration::from_millis(150))? else { continue };
        if m.get("id").and_then(Value::as_u64) != Some(id) {
            continue;
        }
        if let Some(e) = m.get("error").and_then(|e| e["message"].as_str()) {
            return Err(format!("annotate: {e}").into());
        }
        if let Some(ex) = m.pointer("/result/exceptionDetails") {
            let msg = ex.pointer("/exception/description").or_else(|| ex.get("text")).and_then(Value::as_str).unwrap_or("JS exception");
            // Navigating away destroys the isolated world, and the annotation with it.
            return Err(format!("annotation ended: {}", msg.lines().next().unwrap_or(msg)).into());
        }
        break m.pointer("/result/result/value").cloned().unwrap_or(Value::Null);
    };
    if v["cancelled"] == true || v.is_null() {
        return Ok("annotation cancelled".into());
    }
    // Let the page repaint without the toolbar, capture it with the markers, then clean up.
    sleep(Duration::from_millis(200));
    let png = p.screenshot(false);
    drop(p.cdp.call("Runtime.evaluate", json!({ "expression": "globalThis.__hbAnn && globalThis.__hbAnn.cleanup()", "contextId": ctx }), Some(&sid)));
    drop(p);
    let (host, target) = agent::resolve_target(agent_flag, cfg)?;
    let n = agent::send_annotations(host, &target, &v, png.ok().as_deref(), cfg)?;
    Ok(format!("✓ sent {n} annotation{} to {target}", if n == 1 { "" } else { "s" }))
}

/// For the CLI: run until done, with no way to send early (the page's Send button does it).
pub fn run_blocking(cfg: &Config, tab: Option<usize>, agent_flag: Option<&str>) -> R<String> {
    let id = page::resolve(cfg, tab, false)?.tab.id.clone();
    let (_keep, rx) = std::sync::mpsc::channel();
    run(cfg, &id, agent_flag, rx)
}
