# Run `throng evolve` on one benchmark problem and write results\<problem>-<n>-<date>.json.
# usage: bench\evolve\run.ps1 <problem> <n> <models a,b> <max-samples> <seed>
# env: THRONG = path to the throng binary (default: throng), PYTHON (default: python)
param([Parameter(Mandatory)][string]$Problem, [Parameter(Mandatory)][int]$N, [Parameter(Mandatory)][string]$Models,
      [Parameter(Mandatory)][int]$MaxSamples, [Parameter(Mandatory)][int]$Seed)
$ErrorActionPreference = "Stop"
$here = $PSScriptRoot
$throng = if ($env:THRONG) { $env:THRONG } else { "throng" }
$py = if ($env:PYTHON) { $env:PYTHON } else { "python" }
$src = Join-Path $here $Problem
if (-not (Test-Path $src)) { throw "no such problem: $src" }
$date = Get-Date -Format "yyyyMMdd-HHmmss"
$work = Join-Path ([IO.Path]::GetTempPath()) ("evolve-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory $work | Out-Null
Copy-Item "$src\*.py", "$src\problem.md" $work
$sha = try { (git -C $here rev-parse --short HEAD) } catch { "unknown" }
if (-not $sha) { $sha = "unknown" }
$version = try { ((& $throng --version) -split "\s+")[-1] } catch { "unknown" }
$name = "$Problem-$N-$date"
$sw = [Diagnostics.Stopwatch]::StartNew()
$summary = & $throng evolve --repo $work --evaluator "$py evaluator.py --n $N" --seed program.py `
  --problem "$work\problem.md" --models $Models --max-samples $MaxSamples --rng-seed $Seed --name $name --json
if ($LASTEXITCODE -ne 0) { throw "throng evolve failed" }
$sw.Stop()
$summary | Set-Content -Encoding utf8 "$work\summary.json"
New-Item -ItemType Directory -Force "$here\results" | Out-Null
& $py "$here\collect.py" --summary "$work\summary.json" --run-dir "$work\.throng\evolve\$name" `
  --problem "$Problem-$N" --models $Models --max-samples $MaxSamples --seed $Seed --wall-secs $sw.Elapsed.TotalSeconds `
  --version $version --git-sha $sha --out "$here\results\$name.json"
