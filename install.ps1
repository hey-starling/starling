# Installs the Reason Network engine on its own for Windows (without Reason sign-in: names aren't verified). In PowerShell:
#
#   & ([scriptblock]::Create((gh release download --repo maxgent-ai/reason --pattern install.ps1 --output - | Out-String -Width 4096)))
#   & ([scriptblock]::Create((gh release download --repo maxgent-ai/reason --pattern install.ps1 --output - | Out-String -Width 4096))) <team link>
#   & ([scriptblock]::Create((gh release download --repo maxgent-ai/reason --pattern install.ps1 --output - | Out-String -Width 4096))) <team link> --as <name>
#   & ([scriptblock]::Create((gh release download --repo maxgent-ai/reason --pattern install.ps1 --output - | Out-String -Width 4096))) init <team> --as <name>
#
# From cmd: powershell -c "<the line>". The line has no $, so PowerShell does not expand it before that runs.
# Out-String makes the script one string (gh's stdout is an array of lines). -Width keeps long lines; the default cuts them.
# Environment: REASON_NETWORK_BIN_DIR (default ~\.local\bin; not ~\.reason\bin, which the Reason CLI owns),
# REASON_NETWORK_VERSION (default latest), REASON_NETWORK_REPO (default maxgent-ai/reason, private),
# REASON_NETWORK_DOWNLOAD_BASE (a mirror serving the release files), REASON_NETWORK_ARCHIVE (a zip already on disk;
# its .sha256 sits beside it), REASON_NETWORK_GH (the gh binary, when it is not on PATH),
# REASON_NETWORK_NO_PROMPT (never ask anything: updates).
& {
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'
  function die($msg) { throw "reason-network install: $msg" }

  function Get-GhPath {
    if ($env:REASON_NETWORK_GH) {
      if (Test-Path -LiteralPath $env:REASON_NETWORK_GH) { return $env:REASON_NETWORK_GH }
      return $null
    }
    $cmd = Get-Command gh -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    return $null
  }
  # The release repo is private. curl with no token cannot see it; a missing or logged-out gh is not an error here.
  function Test-GhReady {
    $gh = Get-GhPath
    if (-not $gh) { return $false }
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $env:GH_PROMPT_DISABLED = '1'
    # Only github.com. A bad login for some other host gh knows about must not hide this one.
    & $gh auth status --hostname github.com 1>$null 2>$null
    $ok = ($LASTEXITCODE -eq 0)
    $ErrorActionPreference = $prev
    return $ok
  }

  $repo = if ($env:REASON_NETWORK_REPO) { $env:REASON_NETWORK_REPO } else { 'hey-starling/starling' }
  $bin = if ($env:REASON_NETWORK_BIN_DIR) { $env:REASON_NETWORK_BIN_DIR } else { Join-Path $HOME '.local\bin' }
  $version = if ($env:REASON_NETWORK_VERSION) { $env:REASON_NETWORK_VERSION } else { 'latest' }

  $cpu = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
  $arch = switch ($cpu) { 'AMD64' { 'x86_64' } 'ARM64' { 'aarch64' } default { die "unsupported CPU: $cpu" } }
  $target = "$arch-pc-windows-msvc"

  $asset = "reason-network-$target.zip"
  $tmp = Join-Path ([IO.Path]::GetTempPath()) "reason-network-$([guid]::NewGuid().ToString('n'))"
  New-Item -ItemType Directory $tmp | Out-Null
  try {
    Write-Host "Downloading reason-network for $target..."
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $zip = Join-Path $tmp 'reason-network.zip'
    if ($env:REASON_NETWORK_ARCHIVE) {
      if (-not (Test-Path -LiteralPath $env:REASON_NETWORK_ARCHIVE)) { die "archive not found: $($env:REASON_NETWORK_ARCHIVE)" }
      $sumfile = "$($env:REASON_NETWORK_ARCHIVE).sha256"
      if (-not (Test-Path -LiteralPath $sumfile)) { die "checksum not found: $sumfile" }
      # The name is the platform check. A zip for another CPU can still pass the checksum.
      $name = [IO.Path]::GetFileName($env:REASON_NETWORK_ARCHIVE)
      if ($name -cne $asset) { die "archive $name is not for $target (this machine needs $asset)" }
      Copy-Item -LiteralPath $env:REASON_NETWORK_ARCHIVE -Destination $zip
      Copy-Item -LiteralPath $sumfile -Destination "$zip.sha256"
    } elseif ($env:REASON_NETWORK_DOWNLOAD_BASE) {
      $base = $env:REASON_NETWORK_DOWNLOAD_BASE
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
        die "couldn't download $repo (it is private). Run 'gh auth login', or set REASON_NETWORK_ARCHIVE to an archive you downloaded."
      }
      try { Invoke-WebRequest -UseBasicParsing "$base/$($asset).sha256" -OutFile "$zip.sha256" } catch { die 'checksum download failed; not installing' }
    }
    $want = ([IO.File]::ReadAllText("$zip.sha256") -split '\s+')[0].ToLower()
    $file = [IO.File]::OpenRead($zip)
    try { $got = -join ([Security.Cryptography.SHA256]::Create().ComputeHash($file) | ForEach-Object { $_.ToString('x2') }) } finally { $file.Dispose() }
    if (-not $want -or $want -ne $got) { die 'checksum mismatch; not installing' }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::ExtractToDirectory($zip, $tmp)

    $new = Join-Path $tmp 'reason-network.exe'
    & $new --version | Out-Null
    if ($LASTEXITCODE) { die "the downloaded binary doesn't run here; not installing" }
    New-Item -ItemType Directory -Force $bin | Out-Null
    $exe = Join-Path $bin 'reason-network.exe'
    # Windows can't replace a program that is running, but it can rename it: move the old one aside, and delete
    # the ones set aside before once nothing runs them.
    Get-ChildItem $bin -Filter 'reason-network.*.old' | Remove-Item -Force -ErrorAction SilentlyContinue
    $old = $null
    if (Test-Path $exe) { $old = Join-Path $bin "reason-network.$(Get-Random).old"; Move-Item $exe $old }
    try { Move-Item (Join-Path $tmp 'reason-network.exe') $exe } catch { if ($old) { Move-Item $old $exe }; throw }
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

  # Hand over to reason-network: it asks a few questions (your name, start or join, which agents) when there's someone to ask.
  if ($args.Count -eq 0) {
    if ($env:REASON_NETWORK_NO_PROMPT -or [Console]::IsInputRedirected) { Write-Host ''; Write-Host 'Next, in a terminal: reason-network'; return }
    & $exe
  } elseif ($args[0] -match '^(-.*|init|join|setup)$') {
    & $exe @args
  } else {
    & $exe join @args
  }
  if ($LASTEXITCODE) { throw "reason-network exited with code $LASTEXITCODE" }
} @args
