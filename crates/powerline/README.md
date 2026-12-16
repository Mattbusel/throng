# throng Powerline (experimental)

The wiring in your walls is already a network. HomePlug AV2 adapters turn every outlet into an Ethernet port; throng Powerline turns the machines behind those outlets into one swarm. It discovers enrolled nodes on the electrical segment, registers what each one can do, spreads computation across them with signed and spot-checked results, and exposes the physical devices they front (Home Assistant, ESPHome) to agents over MCP. Links never fall back to Wi-Fi.

```sh
throng-powerline sim          # the whole thing, no hardware needed
throng-powerline mcp --sim    # the same home as an MCP server for your agent
```

## What the simulator demonstrates

A home with four enrolled nodes on simulated powerline channels (rate-shaped from adapter PHY rates, impulse-noise stalls, a plug you can pull), a fifth node enrolled with a neighbor's coordinator, and simulated Home Assistant (REST and MCP server) and ESPHome devices. Every node runs the real agent, and every link is a real Noise XX session.

| | result (Dec 16 2026, this repo's `sim`) |
|---|---|
| Discovery | the 4 enrolled nodes answer signed probes; the neighbor's node on the same wiring stays silent |
| Links | measured echo goodput 224 / 69 / 144 / 122 Mbit/s against channel ceilings of 240 / 72 / 150 / 125 |
| Compute | primes below 2x10^7 = 1,270,607 (exact) across the swarm, while one node lies: caught on its first answer, all its credit revoked, its shards redone elsewhere |
| Failure | a Monte Carlo pi job completes after the attic adapter is unplugged mid-job (shards reassigned) |
| Devices | kitchen light on through HA REST, porch light off through HA's MCP server; front-door unlock and the read-only garage relay refused by node allow lists |

`cargo test -p throng-powerline` runs all of it, plus the MCP interface over JSON-RPC.

## Layers

| module | role |
|---|---|
| `fabric` | HomePlug adapters and PHY rates via Qualcomm's open-plc-utils (`plcstat -t`) |
| `iface` | binds links to the wired NIC on the adapter; wireless interfaces are refused |
| `registry` | single-use `thr1.` invites, coordinator-signed enrollments (swarmnet) |
| `node` / `coord` | signed discovery, pinned Noise links, capability registration, jobs, devices |
| `kernels` / `alloc` | deterministic kernels (so any answer can be re-checked) and link- and load-aware allocation |
| `devices` | Home Assistant REST, Home Assistant MCP (`/api/mcp`), ESPHome `web_server`, behind per-node allow lists (default: read only) |
| `mcp` | `powerline_fabric`, `_nodes`, `_bench`, `_run`, `_devices`, `_device_call`, `_hub_tool` |
| `sim` | channels, adapters, Home Assistant and ESPHome for development |

Hardware setup and the acceptance test (`prove-link`): [docs/powerline.md](../../docs/powerline.md).
