# throng Powerline: hardware guide and acceptance test

Experimental. Goal: throng talks to a remote compute node over household electrical wiring, with no Wi-Fi in the path, and proves it.

## What you need

- Two HomePlug AV2 powerline adapters with an Ethernet port (any vendor's kit; open-plc-utils speaks to Qualcomm/Atheros-based ones, which most kits are). Plug them straight into wall outlets, not surge strips.
- Two machines with wired Ethernet: the coordinator and a node (any PC, laptop, Raspberry Pi or OpenWrt box). Wi-Fi can stay on: links are bound to the wired NIC, and a wireless interface is refused.
- Optional, for the adapter-level proof: [open-plc-utils](https://github.com/qca/open-plc-utils) (`make && sudo make install` on Linux; `plcstat` needs root or CAP_NET_RAW; on Windows it needs Npcap). Point `THRONG_PLCSTAT` at the binary if it is not on PATH.

Security first: HomePlug kits ship with the same default network key, so a neighbor on the same transformer can join an unpaired network. Press the pair buttons on both adapters (or set a private NMK with open-plc-utils) before you rely on the segment. throng's own links are Noise-encrypted and key-pinned either way.

## Set up

Coordinator (NIC `Ethernet` on adapter A; the target is the segment's broadcast address):

```sh
throng-powerline coord-init --iface Ethernet --target 192.168.1.255:7790 --plc-iface Ethernet
throng-powerline invite            # prints thr1.... and waits for one join
```

Node (NIC `eth0` on adapter B):

```sh
throng-powerline join thr1.... --name attic --iface eth0
throng-powerline node              # foreground; Ctrl-C stops it
```

Devices are opt-in, in the node's `node.json`:

```json
"hubs": [
  { "kind": "home_assistant", "name": "ha", "url": "http://homeassistant.local:8123", "token_env": "HA_TOKEN" },
  { "kind": "home_assistant_mcp", "name": "ha-mcp", "url": "http://homeassistant.local:8123/api/mcp", "token_env": "HA_TOKEN" },
  { "kind": "esphome", "name": "esp", "url": "http://garage-relay.local", "entities": ["switch/relay", "sensor/temperature"] }
],
"allow": [
  { "device": "*", "actions": ["read"] },
  { "device": "ha:light.*", "actions": ["turn_on", "turn_off"] },
  { "device": "ha-mcp:*", "actions": ["tool:HassTurnOn", "tool:HassTurnOff", "tool:GetLiveContext"] }
]
```

## Acceptance test

```sh
throng-powerline prove-link --out powerline-proof.json
```

PASS needs every check:

1. The coordinator's link is bound to a wired NIC (not Wi-Fi).
2. HomePlug adapters answer on the wiring (`plcstat -t`), with PHY rates.
3. The enrolled node is discovered over the segment (signed probe and beacon).
4. The node's end of the link is a wired NIC.
5. The node's NIC MAC appears as the bridged host behind a remote powerline adapter (the BDA column of `plcstat -t`). This is the proof that the bytes crossed the wiring, not some other LAN path.
6. A distributed job runs over the link with a verified answer (primes below 10^7 = 664,579).

The report records goodput (4 MiB echo), 64-byte round trip, adapter PHY rates and node capabilities.

## Status (Dec 16 2026)

- Simulator: complete and in CI (`cargo test -p throng-powerline`).
- Real path: the CLI runs as separate processes (checked on loopback). `prove-link` correctly fails there: no wired NIC and no adapters. On the development PC, `coord-init` refuses `Wi-Fi` (wireless) and `Ethernet` (down: nothing plugged in).
- Not yet run on physical powerline adapters: that is the next step and needs the hardware above.
