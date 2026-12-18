//! End to end on the simulated powerline home: enrollment, discovery,
//! links, distributed compute with a lying node and an unplugged node,
//! devices behind allow lists, and the MCP interface.
use serde_json::{json, Value};
use throng_powerline::{demo, mcp};

#[test]
fn simulated_home_end_to_end() {
    let r = demo::run(true).expect("demo");
    assert_eq!(r["rogue_discovered"], json!(false), "a node enrolled elsewhere must not answer our probes");
    let mut d: Vec<String> = r["discovered"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    d.sort();
    assert_eq!(d, ["attic", "basement", "garage", "kitchen"]);
    assert_eq!(r["all_links_on_powerline"], json!(true));
    // Link goodput depends on how finely the host can sleep; a loaded macOS runner measured
    // 14 Mbit/s on a 72 Mbit/s link. This floor only proves every link carries traffic.
    for l in r["links"].as_array().unwrap() {
        assert!(l["goodput_mbps"].as_f64().unwrap() > 2.0, "{l}");
    }
    // Job 1: exact answer although one node lies; the liar is caught and loses its credit.
    assert_eq!(r["job1"]["answer"], json!("1270607"));
    let fails = r["job1"]["spot_check_failures"].as_array().unwrap();
    assert!(fails.iter().all(|f| f.as_str().unwrap().starts_with("basement")) && !fails.is_empty());
    assert!(r["job1"]["done_by"].get("basement").is_none());
    // Job 2: completes after the attic is unplugged mid-job.
    let pi: f64 = r["job2"]["answer"].as_str().unwrap().parse().unwrap();
    assert!((pi - std::f64::consts::PI).abs() < 0.01, "{pi}");
    assert_eq!(r["job2"]["shards"], json!(48));
    // Devices: allowed actions happen, refused ones do not.
    let dv = &r["devices"];
    assert_eq!(dv["kitchen_light_on"]["ok"], json!(true));
    assert_eq!(dv["porch_off_via_mcp"]["ok"], json!(true));
    assert_eq!(dv["front_door_unlock"]["ok"], json!(false));
    assert_eq!(dv["garage_relay_on"]["ok"], json!(false));
    assert_eq!(dv["states_after"], json!({ "light.kitchen": "on", "light.porch": "off", "lock.front_door": "locked", "esp:switch/relay": "OFF" }));
}

#[test]
fn mcp_interface_on_the_simulator() {
    let ctx = mcp::Ctx::Sim(Box::new(demo::Home::build().expect("home")));
    let rpc = |id: u64, method: &str, params: Value| mcp::handle(&ctx, &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).unwrap();
    let init = rpc(1, "initialize", json!({ "protocolVersion": "2025-03-26" }));
    assert_eq!(init["result"]["serverInfo"]["name"], json!("throng-powerline"));
    let tools = rpc(2, "tools/list", json!({}));
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 7);
    let call = |id: u64, name: &str, args: Value| rpc(id, "tools/call", json!({ "name": name, "arguments": args }))["result"].clone();
    let fab = call(3, "powerline_fabric", json!({}));
    assert_eq!(fab["structuredContent"]["adapters"].as_array().unwrap().len(), 5);
    let nodes = call(4, "powerline_nodes", json!({}));
    assert_eq!(nodes["structuredContent"]["result"].as_array().unwrap().len(), 4);
    let run = call(5, "powerline_run", json!({ "job": "primes", "n": 1_000_000, "shards": 12, "spot": 0.5 }));
    assert_eq!(run["structuredContent"]["answer"], json!("78498"), "{run}");
    let on = call(6, "powerline_device_call", json!({ "node": "kitchen", "device": "ha:light.kitchen", "action": "turn_on" }));
    assert_eq!(on["structuredContent"]["ok"], json!(true), "{on}");
    let denied = call(7, "powerline_device_call", json!({ "node": "garage", "device": "esp:switch/relay", "action": "turn_on" }));
    assert_eq!(denied["structuredContent"]["ok"], json!(false));
    let tool = call(8, "powerline_hub_tool", json!({ "node": "kitchen", "hub": "ha-mcp", "tool": "GetLiveContext", "args": {} }));
    assert!(tool["structuredContent"]["detail"]["content"][0]["text"].as_str().unwrap().contains("Kitchen light: on"), "{tool}");
}
