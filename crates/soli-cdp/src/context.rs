//! A browser socket survives disposal of a test's last tab. Page commands
//! carry a flattened session id, Target commands address the browser itself.
use super::{json, Browser, Json};

impl Browser {
    pub fn dispose_context(&mut self) -> Result<(), String> {
        self.session = None;
        self.tabs.clear();
        self.mocks.clear();
        if let Some(id) = self.context.take() {
            self.send(
                "Target.disposeBrowserContext",
                json!({"browserContextId":id}),
            )?;
        }
        self.frame = None;
        self.worlds.clear();
        Ok(())
    }

    pub fn fresh_context(&mut self) -> Result<(), String> {
        self.dispose_context()?;
        let context = self.send(
            "Target.createBrowserContext",
            json!({"disposeOnDetach":true}),
        )?;
        self.context = Some(field(&context, "browserContextId")?);
        self.page_errors.clear();
        self.new_tab()
    }

    pub fn new_tab(&mut self) -> Result<(), String> {
        let target = self.send(
            "Target.createTarget",
            json!({"url":"about:blank","browserContextId":self.context}),
        )?;
        let id = field(&target, "targetId")?;
        self.tabs.push(id.clone());
        self.attach(&id)
    }

    /// Keep a stable order even though getTargets returns the active tab first.
    pub fn tab_count(&mut self) -> Result<usize, String> {
        let list = self.send("Target.getTargets", json!({}))?;
        let ids: Vec<_> = list["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| {
                t["type"] == "page" && t["browserContextId"].as_str() == self.context.as_deref()
            })
            .filter_map(|t| t["targetId"].as_str())
            .collect();
        self.tabs.retain(|id| ids.contains(&id.as_str()));
        for id in ids {
            if !self.tabs.iter().any(|t| t == id) {
                self.tabs.push(id.to_owned());
            }
        }
        Ok(self.tabs.len())
    }

    pub fn switch_tab(&mut self, index: usize) -> Result<(), String> {
        self.tab_count()?;
        let id = self
            .tabs
            .get(index)
            .ok_or_else(|| format!("no tab at index {index}"))?
            .clone();
        self.attach(&id)
    }

    fn attach(&mut self, id: &str) -> Result<(), String> {
        self.frame = None;
        self.worlds.clear();
        if let Some(previous) = self.session.take() {
            // ignored: a popup may already have closed itself.
            let _ = self.send("Target.detachFromTarget", json!({"sessionId":previous}));
        }
        self.send("Target.activateTarget", json!({"targetId":id}))?;
        let attached = self.send(
            "Target.attachToTarget",
            json!({"targetId":id,"flatten":true}),
        )?;
        self.session = Some(field(&attached, "sessionId")?);
        for domain in ["Page.enable", "Runtime.enable", "Network.enable"] {
            self.send(domain, json!({}))?;
        }
        if !self.mocks.is_empty() {
            self.enable_mocks()?;
        }
        Ok(())
    }

    pub fn mock_response(&mut self, url: String, reply: Json) -> Result<(), String> {
        self.mocks.insert(url, reply);
        self.enable_mocks()
    }

    fn enable_mocks(&mut self) -> Result<(), String> {
        // Restrict interception to the registered paths. Always compare the
        // exact URL again since '?' and '*' are globs in CDP.
        let patterns: Vec<_> = self.mocks.keys().map(|u| json!({"urlPattern":u})).collect();
        self.send("Network.setBypassServiceWorker", json!({"bypass":true}))?;
        self.send("Fetch.enable", json!({"patterns":patterns}))
            .map(|_| ())
    }

    // Never call send recursively here. A nested read can consume the pending
    // navigation's reply and strand the outer command.
    pub(super) fn answer_request(&mut self, params: &Json) -> Result<(), String> {
        use base64::Engine;
        let mut reply = json!({"requestId":params["requestId"]});
        let mut method = "Fetch.continueRequest";
        if let Some(mock) = params["request"]["url"]
            .as_str()
            .and_then(|u| self.mocks.get(u))
        {
            method = "Fetch.fulfillRequest";
            reply["responseCode"] = mock["status"].clone();
            reply["responseHeaders"] = json!([{"name":"Content-Type","value":mock["contentType"]}]);
            reply["body"] = json!(base64::engine::general_purpose::STANDARD
                .encode(mock["body"].as_str().unwrap_or_default()));
        }
        self.next_id += 1;
        self.socket
            .send(tungstenite::Message::Text(
                json!({"id":self.next_id,"sessionId":self.session,"method":method,"params":reply})
                    .to_string(),
            ))
            .map_err(|e| format!("responding to intercepted request: {e}"))
    }
}

fn field(obj: &Json, key: &str) -> Result<String, String> {
    obj[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("DevTools returned no {key}"))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn endpoint(port: u16) -> Option<String> {
    let info: Json = ureq::get(&format!("http://127.0.0.1:{port}/json/version"))
        .timeout(super::READY_TIMEOUT)
        .call()
        .ok()?
        .into_json()
        .ok()?;
    let url = info["webSocketDebuggerUrl"].as_str()?;
    url.starts_with(&format!("ws://127.0.0.1:{port}/devtools/browser/"))
        .then(|| url.to_owned())
}
#[cfg(target_arch = "wasm32")]
pub(super) fn endpoint(_: u16) -> Option<String> {
    None
}

// Select a direct child frame by its owner. Use its main world, not a new
// isolated world: evaluate() must see globals created by the application's JS.
impl Browser {
    pub fn select_frame(&mut self, selector: Option<&str>) -> Result<(), String> {
        self.frame = None;
        let Some(selector) = selector else {
            return Ok(());
        };
        let root = self.send("DOM.getDocument", json!({"depth":0}))?;
        let node = self.send(
            "DOM.querySelector",
            json!({"nodeId":root["root"]["nodeId"],"selector":selector}),
        )?;
        let id = &node["nodeId"];
        if id == 0 {
            return Err(format!("no iframe at {selector}"));
        }
        let info = self.send("DOM.describeNode", json!({"nodeId":id}))?;
        let frame = field(&info["node"], "frameId")?;
        if !self.worlds.contains_key(&frame) {
            return Err("frame is not ready or runs in a separate process. Use --browser=playwright for cross-origin frames".to_owned());
        }
        self.send("DOM.scrollIntoViewIfNeeded", json!({"nodeId":id}))?;
        self.frame = Some((frame, id.clone()));
        Ok(())
    }

    pub(super) fn screen_point(&mut self, x: f64, y: f64) -> Result<(f64, f64), String> {
        let Some((_, node)) = &self.frame else {
            return Ok((x, y));
        };
        let model = self.send("DOM.getBoxModel", json!({"nodeId":node}))?;
        let quad = &model["model"]["content"];
        Ok((
            x + quad[0].as_f64().ok_or("iframe has no bounds")?,
            y + quad[1].as_f64().ok_or("iframe has no bounds")?,
        ))
    }
}
