# throng for Claude Code

**throng is the open-source coding agent that hands back only the changes your tests verified.**

Install the [Throng CLI](https://throng.tensorust.com/install#cli) on PATH and restart Claude Code after upgrading.

## Done guard

The plugin adds a Stop hook. When a turn changed files in a Git repository and `throng check` fails, the hook sends Claude back to work with the names of the failing tests, up to 3 times per session. It allows the stop, with a line saying the change was not verified, when the repository has no check or the check cannot run (for example, its test tool is not installed). It needs Node.js 18 or later on PATH. Set `THRONG_HOOK_DISABLE=1` to turn it off. Details, Codex setup and settings: [docs/hooks.md](../../docs/hooks.md).

## Restore a vault after an update

With Throng CLI 0.5.20 or later on PATH, point Throng at the existing folder containing your Markdown notes. In PowerShell, replace the example path with your own.

```powershell
throng vault set "C:\Notes\My Vault"
throng vault status
```

This saves the folder in your user config across restarts and updates. Pass all folders in one command to keep multiple vaults. If write-back is enabled, it targets the first folder. Restart running Throng sessions or reload the editor window. Check the path and note count before continuing.

For a temporary additional folder in PowerShell, use `$env:THRONG_VAULT = 'C:\Notes\My Vault'`. The Command Prompt syntax `set "NAME=value"` does not export an environment variable in PowerShell.
