// Screenshots of the UI against a running dev server (npm run dev + throng serve
// --port 7899 --token dev), for quick visual checks. Headless.
//
//   node e2e/look.mjs <outdir> [script.js]
//
// The optional script runs in the page after load; it may call shot("name").

import { chromium } from "playwright-core";
import { readFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";

const out = process.argv[2] ?? ".";
mkdirSync(out, { recursive: true });
const steps = process.argv[3] ? readFileSync(process.argv[3], "utf8") : "";
const browser = await chromium.launch({ channel: "msedge", headless: true });
const page = await browser.newPage({ viewport: { width: Number(process.env.W ?? 1600), height: Number(process.env.H ?? 960) } });
const errors = [];
page.on("pageerror", (e) => errors.push(String(e)));
page.on("console", (m) => m.type() === "error" && errors.push(m.text()));
const shot = async (name) => {
  await page.screenshot({ path: join(out, `${name}.png`) });
  console.log(`shot ${name}`);
};
const wait = (ms) => page.waitForTimeout(ms);
try {
  await page.goto(process.env.URL ?? "http://localhost:5173/?token=dev");
  await wait(1500);
  if (steps) await new Function("page", "shot", "wait", `return (async () => { ${steps} })()`)(page, shot, wait);
  else await shot("home");
} finally {
  await browser.close();
}
console.log(errors.length ? `errors:\n${errors.join("\n")}` : "errors: none");
