import js from "@eslint/js";
import tseslint from "typescript-eslint";
import globals from "globals";

export default tseslint.config(
  { ignores: ["dist", "webview", "node_modules"] },
  js.configs.recommended,
  ...tseslint.configs.recommended,
  { languageOptions: { globals: { ...globals.node } } },
  // Test harnesses run some functions inside the headless browser page.
  { files: ["test/**"], languageOptions: { globals: { ...globals.node, ...globals.browser } } },
  // The editor test suite is CommonJS: VS Code loads it with require().
  { files: ["**/*.cjs"], rules: { "@typescript-eslint/no-require-imports": "off" } },
);
