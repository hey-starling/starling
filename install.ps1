# Installs Starling for Windows. In PowerShell:
#
#   irm https://github.com/hey-starling/starling/releases/latest/download/install.ps1 | iex
#
# Environment: STARLING_BIN_DIR (default ~\.local\bin), STARLING_VERSION (default latest),
# STARLING_REPO (default hey-starling/starling), STARLING_DOWNLOAD_BASE (a mirror serving the release files),
# STARLING_ARCHIVE (a zip already on disk; its .sha256 sits beside it), STARLING_GH (the gh binary, when not on PATH),
# STARLING_NO_PROMPT (never ask anything: updates). Legacy REASON_NETWORK_* env vars are also accepted as fallbacks.
& {
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'
  function die($msg) { throw "starling install: $msg" }
  function Get-Env($name, $legacy) {
    $v = [Environment]::GetEnvironmentVariable($name)
    if ($v) { return $v }
    return [Environment]::GetEnvironmentVariable($legacy)
  }

  function Get-GhPath {
    $ghEnv = Get-Env 'STARLING_GH' 'REASON_NETWORK_GH'
    if ($ghEnv) {
      if (Test-Path -LiteralPath $ghEnv) { return $ghEnv }
      return $null
    }
    $cmd = Get-Command gh -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    return $null
  }
  function Test-GhReady {
    $gh = Get-GhPath
    if (-not $gh) { return $false }
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $env:GH_PROMPT_DISABLED = '1'
    & $gh auth status --hostname github.com 1>$null 2>$null
    $ok = ($LASTEXITCODE -eq 0)
    $ErrorActionPreference = $prev
    return $ok
  }

  $repo = Get-Env 'STARLING_REPO' 'REASON_NETWORK_REPO'
  if (-not $repo) { $repo = 'hey-starling/starling' }
  $bin = Get-Env 'STARLING_BIN_DIR' 'REASON_NETWORK_BIN_DIR'
  if (-not $bin) { $bin = Join-Path $HOME '.local\bin' }
  $version = Get-Env 'STARLING_VERSION' 'REASON_NETWORK_VERSION'
  if (-not $version) { $version = 'latest' }
  $archiveEnv = Get-Env 'STARLING_ARCHIVE' 'REASON_NETWORK_ARCHIVE'
  $downloadBase = Get-Env 'STARLING_DOWNLOAD_BASE' 'REASON_NETWORK_DOWNLOAD_BASE'
  $noPrompt = Get-Env 'STARLING_NO_PROMPT' 'REASON_NETWORK_NO_PROMPT'

  $cpu = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
  $arch = switch ($cpu) { 'AMD64' { 'x86_64' } 'ARM64' { 'aarch64' } default { die "unsupported CPU: $cpu" } }
  $target = "$arch-pc-windows-msvc"

  $asset = "starling-$target.zip"
  $tmp = Join-Path ([IO.Path]::GetTempPath()) "starling-$([guid]::NewGuid().ToString('n'))"
  New-Item -ItemType Directory $tmp | Out-Null
  try {
    Write-Host "Downloading starling for $target..."
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $zip = Join-Path $tmp 'starling.zip'
    if ($archiveEnv) {
      if (-not (Test-Path -LiteralPath $archiveEnv)) { die "archive not found: $archiveEnv" }
      $sumfile = "$archiveEnv.sha256"
      if (-not (Test-Path -LiteralPath $sumfile)) { die "checksum not found: $sumfile" }
      $name = [IO.Path]::GetFileName($archiveEnv)
      if ($name -cne $asset) { die "archive $name is not for $target (this machine needs $asset)" }
      Copy-Item -LiteralPath $archiveEnv -Destination $zip
      Copy-Item -LiteralPath $sumfile -Destination "$zip.sha256"
    } elseif ($downloadBase) {
      $base = $downloadBase
      try { Invoke-WebRequest -UseBasicParsing "$base/$asset" -OutFile $zip } catch { die "download failed ($base/$asset)" }
      try { Invoke-WebRequest -UseBasicParsing "$base/$($asset).sha256" -OutFile "$zip.sha256" } catch { die 'checksum download failed; not installing' }
    } elseif (Test-GhReady) {
      $gh = Get-GhPath
      $ghArgs = @('release', 'download')
      if ($version -ne 'latest') { $ghArgs += $version }
      $ghArgs += @('--repo', $repo, '--pattern', $asset, '--pattern', "$($asset).sha256", '--dir', $tmp, '--clobber')
      $env:GH_PROMPT_DISABLED = '1'
      & $gh @ghArgs
      if ($LASTEXITCODE -ne 0) { die "download failed (gh release download --repo $repo)" }
      Move-Item -LiteralPath (Join-Path $tmp $asset) -Destination $zip -Force
      Move-Item -LiteralPath (Join-Path $tmp "$($asset).sha256") -Destination "$zip.sha256" -Force
    } else {
      if ($version -eq 'latest') { $base = "https://github.com/$repo/releases/latest/download" }
      else { $base = "https://github.com/$repo/releases/download/$version" }
      try { Invoke-WebRequest -UseBasicParsing "$base/$asset" -OutFile $zip } catch {
        die "couldn't download $base/$asset. Check your network, or set STARLING_ARCHIVE to an archive you downloaded."
      }
      try { Invoke-WebRequest -UseBasicParsing "$base/$($asset).sha256" -OutFile "$zip.sha256" } catch { die 'checksum download failed; not installing' }
    }
    $want = ([IO.File]::ReadAllText("$zip.sha256") -split '\s+')[0].ToLower()
    $file = [IO.File]::OpenRead($zip)
    try { $got = -join ([Security.Cryptography.SHA256]::Create().ComputeHash($file) | ForEach-Object { $_.ToString('x2') }) } finally { $file.Dispose() }
    if (-not $want -or $want -ne $got) { die 'checksum mismatch; not installing' }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::ExtractToDirectory($zip, $tmp)

    $new = Join-Path $tmp 'starling.exe'
    & $new --version | Out-Null
    if ($LASTEXITCODE) { die "the downloaded binary doesn't run here; not installing" }
    New-Item -ItemType Directory -Force $bin | Out-Null
    $exe = Join-Path $bin 'starling.exe'
    Get-ChildItem $bin -Filter 'starling.*.old' | Remove-Item -Force -ErrorAction SilentlyContinue
    $old = $null
    if (Test-Path $exe) { $old = Join-Path $bin "starling.$(Get-Random).old"; Move-Item $exe $old }
    try { Move-Item (Join-Path $tmp 'starling.exe') $exe } catch { if ($old) { Move-Item $old $exe }; throw }
  } finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
  }
  Write-Host "Installed $exe ($(& $exe --version))"

  $path = [Environment]::GetEnvironmentVariable('Path', 'User')
  if (($path -split ';') -notcontains $bin) {
    [Environment]::SetEnvironmentVariable('Path', (@($path -split ';' | Where-Object { $_ }) + $bin) -join ';', 'User')
    $env:Path = "$env:Path;$bin"
    Write-Host "Added $bin to your PATH (open a new terminal to use it there)."
  }

  if ($args.Count -eq 0) {
    if ($noPrompt -or [Console]::IsInputRedirected) { Write-Host ''; Write-Host 'Next, in a terminal: starling'; return }
    & $exe
  } elseif ($args[0] -match '^(-.*|init|join|setup)$') {
    & $exe @args
  } else {
    & $exe join @args
  }
  if ($LASTEXITCODE) { throw "starling exited with code $LASTEXITCODE" }
} @args
