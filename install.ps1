# Install throng on Windows from the GitHub release assets.
#
#   irm https://raw.githubusercontent.com/Mattbusel/throng/main/install.ps1 | iex
#
# Environment:
#   THRONG_VERSION          release tag to install, e.g. v0.2.0 (default: latest)
#   THRONG_INSTALL_DIR      where throng.exe goes (default: %LOCALAPPDATA%\Programs\throng)
#   THRONG_DOWNLOAD_URL     base URL or local folder holding the assets (mirrors, tests)
#   THRONG_NO_MODIFY_PATH=1 do not add the install folder to your user PATH
#
# Every download is checked against its published sha256.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Install-Throng {
    $repo = 'Mattbusel/throng'
    $arch = $null
    try { $arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() } catch { }
    if (-not $arch) {
        $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    }
    switch -Regex ($arch) {
        '^(X64|AMD64)$' { $target = 'x86_64-pc-windows-msvc' }
        '^(Arm64|ARM64)$' { $target = 'aarch64-pc-windows-msvc' }
        default { throw "throng-install: no prebuilt binary for $arch; build from source: cargo install throng" }
    }

    $version = if ($env:THRONG_VERSION) { $env:THRONG_VERSION } else { 'latest' }
    if ($env:THRONG_DOWNLOAD_URL) {
        $base = $env:THRONG_DOWNLOAD_URL.TrimEnd('/', '\')
    } elseif ($version -eq 'latest') {
        $base = "https://github.com/$repo/releases/latest/download"
    } else {
        $base = "https://github.com/$repo/releases/download/$version"
    }
    $name = "throng-$target"
    $dir = if ($env:THRONG_INSTALL_DIR) { $env:THRONG_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\throng' }

    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("throng-install-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        Write-Host "throng-install: downloading $name ($version)"
        $zip = Join-Path $tmp "$name.zip"
        $sum = Join-Path $tmp "$name.zip.sha256"
        if ($base -match '^(https?|file)://') {
            [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
            Invoke-WebRequest -UseBasicParsing -Uri "$base/$name.zip" -OutFile $zip
            Invoke-WebRequest -UseBasicParsing -Uri "$base/$name.zip.sha256" -OutFile $sum
        } else {
            Copy-Item (Join-Path $base "$name.zip") $zip
            Copy-Item (Join-Path $base "$name.zip.sha256") $sum
        }
        $want = ((Get-Content $sum -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
        $got = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
        if (-not $want -or $want -ne $got) { throw "throng-install: sha256 mismatch for $name.zip (expected $want, got $got)" }
        Write-Host 'throng-install: sha256 ok'

        Expand-Archive -Path $zip -DestinationPath $tmp -Force
        $exe = Join-Path $tmp "$name\throng.exe"
        if (-not (Test-Path $exe)) { throw "throng-install: archive does not contain $name\throng.exe" }
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $dest = Join-Path $dir 'throng.exe'
        $old = "$dest.old"
        # A running exe can be renamed but not overwritten, so move the old one
        # aside first. Antivirus may hold a fresh exe for a moment: retry.
        $done = $false
        for ($i = 0; $i -lt 20 -and -not $done; $i++) {
            try {
                Remove-Item $old -Force -ErrorAction SilentlyContinue
                if (Test-Path $dest) { Move-Item $dest $old -Force }
                Copy-Item $exe $dest -Force
                $done = $true
            } catch {
                $last = $_.Exception.Message
                Start-Sleep -Milliseconds 500
            }
        }
        if (-not $done) { throw "throng-install: could not replace ${dest}: $last" }
        Remove-Item $old -Force -ErrorAction SilentlyContinue
        $ver = & $dest --version 2>$null
        Write-Host "throng-install: installed $ver to $dest"

        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        $parts = @($userPath -split ';' | Where-Object { $_ })
        if ($parts -contains $dir) {
            # already on PATH
        } elseif ($env:THRONG_NO_MODIFY_PATH -eq '1') {
            Write-Host "throng-install: $dir is not on PATH; add it to run throng from any folder"
        } else {
            [Environment]::SetEnvironmentVariable('Path', (@($parts) + $dir) -join ';', 'User')
            $env:Path = "$env:Path;$dir"
            Write-Host "throng-install: added $dir to your user PATH (new terminals pick it up)"
        }

        # What is ready and what is missing (a model: Claude plan, API key or Ollama).
        Write-Host ""
        # Windows PowerShell turns a native command's stderr into errors; doctor's
        # notices must never fail the install.
        $prevPref = $ErrorActionPreference
        try {
            $ErrorActionPreference = 'Continue'
            & $dest doctor 2>&1 | ForEach-Object { Write-Host "$_" }
        } catch {
        } finally {
            $ErrorActionPreference = $prevPref
        }
        Write-Host ""
        Write-Host "throng-install: next, cd into a project and run: throng"
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }
}

Install-Throng
