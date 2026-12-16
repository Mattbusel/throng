//! Physical devices behind a node: Home Assistant (REST API, or its MCP
//! server at /api/mcp) and ESPHome devices (web_server REST). Every read and
//! every action passes the node's allow list first; the default allows reads only.

use crate::http::{request, Reply};
use crate::Device;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

const T: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HubConfig {
    /// "home_assistant" (REST), "home_assistant_mcp" (HA's MCP server) or "esphome".
    pub kind: String,
    /// Short name used in device ids ("ha" -> "ha:light.kitchen").
    pub name: String,
    /// Base URL: http://homeassistant.local:8123, http://homeassistant.local:8123/api/mcp, http://esp-relay.local
    pub url: String,
    /// Environment variable holding the HA long-lived access token.
    #[serde(default)]
    pub token_env: Option<String>,
    /// Inline token: for the simulator only.
    #[serde(default)]
    pub token: Option<String>,
    /// ESPHome: entities to expose ("switch/relay", "sensor/temperature").
    #[serde(default)]
    pub entities: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AllowRule {
    /// Glob over device ids ("ha:light.*") or hub tools ("ha-mcp:*").
    pub device: String,
    /// "read", "turn_on", "turn_off", "toggle", or "tool:<name>" ("tool:*" for any tool).
    pub actions: Vec<String>,
}

pub fn default_allow() -> Vec<AllowRule> {
    vec![AllowRule { device: "*".into(), actions: vec!["read".into()] }]
}

pub fn allowed(rules: &[AllowRule], device: &str, action: &str) -> bool {
    rules.iter().any(|r| crate::glob(&r.device, device) && r.actions.iter().any(|a| a == action || crate::glob(a, action)))
}

impl HubConfig {
    fn token(&self) -> Option<String> {
        self.token.clone().or_else(|| self.token_env.as_ref().and_then(|v| std::env::var(v).ok()))
    }
    fn auth(&self) -> Option<String> {
        self.token().map(|t| format!("Bearer {t}"))
    }
    fn get(&self, path: &str) -> Result<Reply, String> {
        let a = self.auth();
        let h: Vec<(&str, &str)> = a.as_deref().map(|a| vec![("Authorization", a)]).unwrap_or_default();
        let r = request("GET", &format!("{}{path}", self.url.trim_end_matches('/')), &h, None, T).map_err(|e| format!("{}: {e}", self.name))?;
        if r.status >= 300 {
            return Err(format!("{}: HTTP {} {}", self.name, r.status, r.text().chars().take(200).collect::<String>()));
        }
        Ok(r)
    }
    fn post(&self, url: &str, body: &Value, extra: &[(&str, &str)]) -> Result<Reply, String> {
        let a = self.auth();
        let mut h: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
        if let Some(a) = a.as_deref() {
            h.push(("Authorization", a));
        }
        h.extend_from_slice(extra);
        let b = serde_json::to_vec(body).unwrap_or_default();
        let r = request("POST", url, &h, Some(&b), T).map_err(|e| format!("{}: {e}", self.name))?;
        if r.status >= 300 {
            return Err(format!("{}: HTTP {} {}", self.name, r.status, r.text().chars().take(200).collect::<String>()));
        }
        Ok(r)
    }

    /// Devices this hub exposes (REST hubs; an MCP hub lists tools instead).
    pub fn devices(&self) -> Result<Vec<Device>, String> {
        match self.kind.as_str() {
            "home_assistant" => {
                let v = self.get("/api/states")?.json().map_err(|e| e.to_string())?;
                Ok(v.as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|s| {
                                let id = s["entity_id"].as_str()?;
                                Some(Device {
                                    id: format!("{}:{id}", self.name),
                                    name: s["attributes"]["friendly_name"].as_str().unwrap_or(id).into(),
                                    state: s["state"].as_str().unwrap_or("").into(),
                                    attributes: s["attributes"].clone(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default())
            }
            "esphome" => self
                .entities
                .iter()
                .map(|e| {
                    let v = self.get(&format!("/{e}"))?.json().map_err(|x| x.to_string())?;
                    let state = v["state"].as_str().map(String::from).or_else(|| v["value"].as_f64().map(|f| f.to_string())).unwrap_or_default();
                    Ok(Device { id: format!("{}:{e}", self.name), name: v["name"].as_str().unwrap_or(e).into(), state, attributes: v })
                })
                .collect(),
            _ => Ok(Vec::new()),
        }
    }

    /// Act on one of this hub's devices (`entity` without the hub prefix).
    pub fn act(&self, entity: &str, action: &str) -> Result<Value, String> {
        match self.kind.as_str() {
            "home_assistant" => {
                let domain = entity.split('.').next().unwrap_or("");
                let r = self.post(&format!("{}/api/services/{domain}/{action}", self.url.trim_end_matches('/')), &json!({ "entity_id": entity }), &[])?;
                Ok(r.json().unwrap_or(Value::Null))
            }
            "esphome" => {
                let r = self.post(&format!("{}/{entity}/{action}", self.url.trim_end_matches('/')), &json!({}), &[])?;
                Ok(json!({ "status": r.status }))
            }
            k => Err(format!("hub kind {k} has no device actions; use its tools")),
        }
    }

    /// MCP (Streamable HTTP, JSON-RPC 2.0) request to an MCP hub.
    fn mcp(&self, session: &mut Option<String>, method: &str, params: Value, id: Option<u64>) -> Result<Value, String> {
        let mut body = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        if let Some(i) = id {
            body["id"] = json!(i);
        }
        let sid = session.clone();
        let mut extra: Vec<(&str, &str)> = vec![("Accept", "application/json, text/event-stream")];
        if let Some(s) = sid.as_deref() {
            extra.push(("Mcp-Session-Id", s));
        }
        let r = self.post(&self.url, &body, &extra)?;
        if let Some(s) = r.header("mcp-session-id") {
            *session = Some(s.to_string());
        }
        if id.is_none() {
            return Ok(Value::Null);
        }
        let v: Value = if r.content_type.contains("event-stream") {
            r.text().lines().filter_map(|l| l.strip_prefix("data:")).filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok()).find(|v| v.get("id").is_some()).ok_or("MCP: no response event")?
        } else {
            r.json().map_err(|e| e.to_string())?
        };
        if let Some(e) = v.get("error") {
            return Err(format!("MCP {method}: {e}"));
        }
        Ok(v["result"].clone())
    }

    fn mcp_open(&self) -> Result<Option<String>, String> {
        let mut s = None;
        self.mcp(&mut s, "initialize", json!({ "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "throng-powerline", "version": env!("CARGO_PKG_VERSION") } }), Some(1))?;
        self.mcp(&mut s, "notifications/initialized", json!({}), None)?;
        Ok(s)
    }

    pub fn tools(&self) -> Result<Vec<Value>, String> {
        if self.kind != "home_assistant_mcp" {
            return Ok(Vec::new());
        }
        let mut s = self.mcp_open()?;
        let r = self.mcp(&mut s, "tools/list", json!({}), Some(2))?;
        Ok(r["tools"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|mut t| {
                t["hub"] = json!(self.name);
                t
            })
            .collect())
    }

    pub fn call_tool(&self, tool: &str, args: Value) -> Result<Value, String> {
        if self.kind != "home_assistant_mcp" {
            return Err(format!("{} is not an MCP hub", self.name));
        }
        let mut s = self.mcp_open()?;
        self.mcp(&mut s, "tools/call", json!({ "name": tool, "arguments": args }), Some(3))
    }
}

/// All hubs of a node, behind its allow list.
pub struct DeviceLayer {
    pub hubs: Vec<HubConfig>,
    pub allow: Vec<AllowRule>,
}

impl DeviceLayer {
    pub fn list(&self) -> (Vec<Device>, Vec<Value>, Vec<String>) {
        let (mut devs, mut tools, mut errs) = (Vec::new(), Vec::new(), Vec::new());
        for h in &self.hubs {
            match h.devices() {
                Ok(d) => devs.extend(d.into_iter().filter(|d| allowed(&self.allow, &d.id, "read"))),
                Err(e) => errs.push(e),
            }
            match h.tools() {
                Ok(t) => tools.extend(t.into_iter().filter(|t| allowed(&self.allow, &format!("{}:{}", h.name, t["name"].as_str().unwrap_or("")), "read"))),
                Err(e) => errs.push(e),
            }
        }
        (devs, tools, errs)
    }

    pub fn act(&self, id: &str, action: &str) -> Result<Value, String> {
        if !allowed(&self.allow, id, action) {
            return Err(format!("not allowed: {action} on {id} (node allow list)"));
        }
        let (hub, entity) = id.split_once(':').ok_or("device id must be <hub>:<entity>")?;
        let h = self.hubs.iter().find(|h| h.name == hub).ok_or_else(|| format!("no hub {hub}"))?;
        h.act(entity, action)
    }

    pub fn tool(&self, hub: &str, tool: &str, args: Value) -> Result<Value, String> {
        if !allowed(&self.allow, &format!("{hub}:{tool}"), &format!("tool:{tool}")) {
            return Err(format!("not allowed: tool {tool} on hub {hub} (node allow list)"));
        }
        let h = self.hubs.iter().find(|h| h.name == hub).ok_or_else(|| format!("no hub {hub}"))?;
        h.call_tool(tool, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn allow_list() {
        let d = default_allow();
        assert!(allowed(&d, "ha:light.kitchen", "read"));
        assert!(!allowed(&d, "ha:light.kitchen", "turn_on"));
        let r = vec![
            AllowRule { device: "ha:light.*".into(), actions: vec!["read".into(), "turn_on".into(), "turn_off".into()] },
            AllowRule { device: "mcp:*".into(), actions: vec!["tool:Hass*".into()] },
        ];
        assert!(allowed(&r, "ha:light.kitchen", "turn_on"));
        assert!(!allowed(&r, "ha:lock.front_door", "turn_on"));
        assert!(allowed(&r, "mcp:HassTurnOn", "tool:HassTurnOn"));
        assert!(!allowed(&r, "mcp:HassTurnOn", "tool:Unlock"));
    }
}
