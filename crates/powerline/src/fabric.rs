//! The powerline medium: HomePlug AV/AV2 adapters on the household wiring.
//!
//! Real hardware is read with Qualcomm's open-plc-utils (BSD-licensed,
//! github.com/qca/open-plc-utils): `plcstat -t -i <iface>` lists the local
//! adapter and every adapter in its AV logical network (AVLN) with the PHY
//! rates between them. Building and running it needs raw Ethernet access
//! (root on Linux, Npcap on Windows). The simulator reports the same shape.

use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlcAdapter {
    /// "LOC" (the adapter the host is plugged into) or "REM".
    pub place: String,
    /// "CCO" (central coordinator of the AVLN) or "STA".
    pub role: String,
    pub tei: u32,
    /// The adapter's own MAC.
    pub mac: String,
    /// Bridged destination address: the host behind the adapter.
    pub bda: String,
    /// PHY rate from the local adapter to this one, Mbit/s (None for LOC).
    pub tx_mbps: Option<u32>,
    pub rx_mbps: Option<u32>,
    pub chipset: String,
    pub firmware: String,
}

/// The powerline segment as the local adapter sees it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FabricView {
    /// "open-plc-utils" or "simulated".
    pub source: String,
    pub adapters: Vec<PlcAdapter>,
}

impl FabricView {
    pub fn local(&self) -> Option<&PlcAdapter> {
        self.adapters.iter().find(|a| a.place == "LOC")
    }
    pub fn remotes(&self) -> impl Iterator<Item = &PlcAdapter> {
        self.adapters.iter().filter(|a| a.place == "REM")
    }
    /// The remote adapter that bridges `host_mac` (a node's NIC), if any.
    pub fn adapter_for_host(&self, host_mac: &str) -> Option<&PlcAdapter> {
        let m = norm_mac(host_mac);
        self.remotes().find(|a| norm_mac(&a.bda) == m)
    }
    /// Lowest PHY rate on the segment, Mbit/s: a planning bound for transfers.
    pub fn bottleneck_mbps(&self) -> Option<u32> {
        self.remotes().filter_map(|a| a.tx_mbps.min(a.rx_mbps).or(a.tx_mbps)).min()
    }
}

pub fn norm_mac(m: &str) -> String {
    m.to_ascii_lowercase().replace('-', ":")
}

/// Parse `plcstat -t` output. Tolerant: header lines and anything that is
/// not a LOC/REM row are skipped; "n/a" rates become None.
pub fn parse_plcstat(out: &str) -> Vec<PlcAdapter> {
    let mut v = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 8 || !(f[0] == "LOC" || f[0] == "REM") {
            continue;
        }
        let rate = |s: &str| s.parse::<u32>().ok();
        v.push(PlcAdapter {
            place: f[0].into(),
            role: f[1].into(),
            tei: f[2].parse().unwrap_or(0),
            mac: f[3].into(),
            bda: f[4].into(),
            tx_mbps: rate(f[5]),
            rx_mbps: rate(f[6]),
            chipset: f[7].into(),
            firmware: f.get(8..).map(|r| r.join(" ")).unwrap_or_default(),
        });
    }
    v
}

/// Run open-plc-utils' `plcstat -t` on `iface` (`plcstat` from PATH unless
/// THRONG_PLCSTAT names the binary).
pub fn discover_hardware(iface: &str) -> Result<FabricView, String> {
    let bin = std::env::var("THRONG_PLCSTAT").unwrap_or_else(|_| "plcstat".into());
    let out = Command::new(&bin)
        .args(["-t", "-i", iface])
        .output()
        .map_err(|e| format!("{bin}: {e}. Install open-plc-utils (github.com/qca/open-plc-utils: make && sudo make install) or set THRONG_PLCSTAT"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let adapters = parse_plcstat(&text);
    if adapters.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("no HomePlug adapter answered on {iface} ({}{})", text.trim(), err.trim()));
    }
    Ok(FabricView { source: "open-plc-utils".into(), adapters })
}

#[cfg(test)]
mod tests {
    use super::*;
    // Shape of open-plc-utils `plcstat -t` (values from a two-adapter AV2 kit).
    const SAMPLE: &str = " P/L NET TEI ------ MAC ------ ------ BDA ------  TX  RX CHIPSET FIRMWARE
 LOC STA 002 00:B0:52:00:00:01 3C:7C:3F:11:22:33 n/a n/a QCA7420 MAC-QCA7420-1.5.0.0026-01-CS-20190509
 REM CCO 001 00:B0:52:00:00:02 B8:27:EB:44:55:66 341 317 QCA7420 MAC-QCA7420-1.5.0.0026-01-CS-20190509
";
    #[test]
    fn parses_plcstat() {
        let v = FabricView { source: "t".into(), adapters: parse_plcstat(SAMPLE) };
        assert_eq!(v.adapters.len(), 2);
        assert_eq!(v.local().unwrap().role, "STA");
        let r = v.adapter_for_host("b8-27-eb-44-55-66").unwrap();
        assert_eq!((r.tx_mbps, r.rx_mbps), (Some(341), Some(317)));
        assert_eq!(v.bottleneck_mbps(), Some(317));
        assert!(r.firmware.starts_with("MAC-QCA7420"));
    }
}
