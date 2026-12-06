# The one-click tester (README.md next to this file). Double-click "Darner Tester.cmd"; no AI, no command line, nothing to
# build. For anyone who wants to help but can't build or test pull requests (owner, 2026-12-06): it measures the Darner
# build that comes with it (the current release, built with the benchmark route in it) on this PC and sends the numbers.
#
# What it does:
#   1. first time only: asks for the title's own executable and a work folder; gets a private Python into tools\python;
#   2. copies the bench kit and the shipped build into the work folder;
#   3. runs the bench kit twice from the kit's shipped save: the first run loads and translates all the shaders (a
#      warm-up, not counted), the second is the one measured;
#   4. writes a result file (hardware + numbers, nothing that identifies the person or the PC), shows it, and asks
#      before sending it.
#
# Pull-request mode (Jesper's design, owner's OK, 2026-12-06): at the start it asks what to test. "A pull request"
# compares a staff-approved pull request ("testcall-ok <commit>" by staff on gtahub) with main: it downloads what a
# build needs into tools\ next to this file after the user agrees (a private Rust, Microsoft's C++ compiler and
# Windows SDK as plain files, the two source zips from gtahub; no Git, nothing installed into Windows), builds both,
# runs main and the pull request twice each, and the board shows the difference.
# Options: -Setup (ask the first-run questions again), -DryRun (checks only), -Release (test the release, no menu),
# -Pr <number> (test that pull request, no menu).
param([switch]$Setup, [switch]$DryRun, [switch]$Release, [int]$Pr = 0)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$cfgFile = Join-Path $env:LOCALAPPDATA 'darner-tester\tester.json'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

function Say([string]$t, [string]$c = 'Gray') { Write-Host $t -ForegroundColor $c }
function Stop-Tester([string]$why) { Say "STOPPED: $why" Red; Say 'Nothing more was done.' Red; exit 1 }
function Ask-YesNo([string]$q) { do { $a = (Read-Host "$q [y/n]").Trim().ToLower() } while ($a -notin 'y', 'n', 'yes', 'no'); return $a.StartsWith('y') }

# ---- 1. set-up -------------------------------------------------------------------------------------------------------
# True when the path is Darner (or another translator) rather than the title: the kit starts the title through the
# shipped darner.exe, so it needs the title's own executable (the owner's first try, 2026-12-06, gave darner.exe).
function Test-NotTitle([string]$exe) { [IO.Path]::GetFileName("$exe") -match '^(darner|victory|larp|xcl).*\.exe$' }

function Get-Config {
    if ((Test-Path -LiteralPath $cfgFile) -and -not $Setup) {
        $saved = Get-Content -Raw -LiteralPath $cfgFile | ConvertFrom-Json
        if (-not (Test-NotTitle $saved.GameExe)) { return $saved }
        Say "The saved executable is Darner itself ($($saved.GameExe)), not the title's own .exe: asking again." Yellow
    }
    Say 'First run: two questions, asked once (saved in %LOCALAPPDATA%\darner-tester\tester.json).' Cyan
    do {
        $exe = (Read-Host "Full path of the title's own executable (the game's .exe in the game folder, not darner.exe)").Trim('" ')
        if ($exe -and (Test-NotTitle $exe)) { Say 'That is Darner itself. Give the title''s own .exe from the game folder, the one Darner starts.' Yellow; $exe = '' }
    } while (-not ($exe -and (Test-Path -LiteralPath $exe -PathType Leaf)))
    $default = 'C:\darner-tester'
    $home2 = (Read-Host "Work folder for the shader cache and the results, about 10 GB (Enter = $default)").Trim('" ')
    if (-not $home2) { $home2 = $default }
    if ($home2 -match '[ ,]') { Stop-Tester 'the work folder path must have no spaces and no commas (the bench kit needs that).' }
    $c = [pscustomobject]@{ GameExe = $exe; Home = $home2 }
    $null = New-Item -ItemType Directory -Force -Path (Split-Path $cfgFile), $home2
    $c | ConvertTo-Json | Set-Content -LiteralPath $cfgFile -Encoding utf8
    return $c
}

# A private Python in tools\python next to this file (Jesper, 2026-12-06): python.org's embeddable build, nothing
# installed into Windows; deleting the tester folder removes it. Its ._pth file is removed so it behaves like a normal
# Python (the script's own folder on sys.path, Lib\site-packages for numpy and pillow).
$pyVersion = '3.12.8'
$pyDir = Join-Path $here 'tools\python'
function Install-Python {
    $exe = Join-Path $pyDir 'python.exe'
    if (Test-Path -LiteralPath $exe) { return $exe }
    if ($DryRun) { Say "Dry run: Python $pyVersion would be downloaded into $pyDir (about 11 MB)." Yellow; return $null }
    Say "Getting a private Python $pyVersion for the bench kit (once, about 11 MB, into $pyDir; nothing is installed into Windows)..." Cyan
    try {
        $null = New-Item -ItemType Directory -Force -Path $pyDir
        $zip = Join-Path $pyDir 'python-embed.zip'
        Invoke-WebRequest -UseBasicParsing -Uri "https://www.python.org/ftp/python/$pyVersion/python-$pyVersion-embed-amd64.zip" -OutFile $zip
        Expand-Archive -LiteralPath $zip -DestinationPath $pyDir -Force
        Remove-Item -LiteralPath $zip
        Get-ChildItem -LiteralPath $pyDir -Filter '*._pth' | Remove-Item
        $getPip = Join-Path $pyDir 'get-pip.py'
        Invoke-WebRequest -UseBasicParsing -Uri 'https://bootstrap.pypa.io/get-pip.py' -OutFile $getPip
        & $exe $getPip --no-warn-script-location --quiet | Out-Host
        if ($LASTEXITCODE -ne 0) { throw 'pip did not install' }
        Remove-Item -LiteralPath $getPip
        return $exe
    } catch {
        # Fallback: a Python already on this PC that has numpy and pillow.
        Say "The private Python could not be set up ($_). Looking for a Python already on this PC..." Yellow
        Remove-Item -LiteralPath $pyDir -Recurse -Force -ErrorAction SilentlyContinue
        foreach ($c in 'py', 'python') {
            if (-not (Get-Command $c -ErrorAction SilentlyContinue)) { continue }
            $p = (& $c -c 'import sys, numpy, PIL; print(sys.executable)' 2>$null | Select-Object -Last 1)
            if ($LASTEXITCODE -eq 0 -and $p -and (Test-Path -LiteralPath "$p".Trim())) { return "$p".Trim() }
        }
        Stop-Tester 'no Python: the download failed and no Python with numpy and pillow is on this PC. Check the internet connection and run again.'
    }
}

function Test-Tools($cfg) {
    if (-not (Test-Path -LiteralPath (Join-Path $here 'darner\darner.exe'))) { Stop-Tester 'the tester zip is incomplete (darner\darner.exe is missing): unzip the whole zip again.' }
    if (-not (Test-Path -LiteralPath (Join-Path $here 'kit\tools\bench.ps1'))) { Stop-Tester 'the tester zip is incomplete (kit\ is missing): unzip the whole zip again.' }
    if (-not (Test-Path -LiteralPath $cfg.GameExe)) { Stop-Tester "the title's executable is gone: $($cfg.GameExe) (run again after fixing it, or delete $cfgFile)" }
    $py = Install-Python
    if (-not $py) { return $null }
    & $py -c 'import numpy, PIL' 2>$null
    if ($LASTEXITCODE -ne 0) {
        Say 'Adding numpy and pillow to the private Python (once)...' Cyan
        & $py -m pip install --quiet --no-warn-script-location numpy pillow | Out-Host
        & $py -c 'import numpy, PIL' 2>$null
        if ($LASTEXITCODE -ne 0) { Stop-Tester 'numpy and pillow did not install into the private Python (see the messages above).' }
    }
    return $py
}

# The shipped build's version (build.txt next to darner.exe: "v2026.12.04.01 <commit>").
function Get-Shipped {
    $t = (Get-Content -LiteralPath (Join-Path $here 'darner\build.txt') -ErrorAction SilentlyContinue | Select-Object -First 1)
    $v, $sha = "$t".Trim() -split '\s+'
    if (-not ($sha -match '^[0-9a-f]{40}$')) { Stop-Tester 'the tester zip is incomplete (darner\build.txt): unzip the whole zip again.' }
    [pscustomobject]@{ Version = $v; Commit = $sha }
}

# The kit and the build, copied into the work folder (no spaces there; the kit refuses paths with them).
function Set-Kit($cfg) {
    $kit = Join-Path $cfg.Home 'kit'
    & robocopy (Join-Path $here 'kit') $kit /E /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { Stop-Tester 'could not copy the bench kit' }
    $layer = Join-Path $cfg.Home 'layer'
    $rel = Join-Path $layer 'target\release'
    $null = New-Item -ItemType Directory -Force -Path $rel
    & robocopy (Join-Path $here 'darner') $rel /E /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { Stop-Tester 'could not copy the shipped Darner build' }
    [ordered]@{
        GameExe = $cfg.GameExe; LayerDir = $layer; CacheDir = (Join-Path $cfg.Home 'cache'); Python = $script:py
        ResultsDir = 'results'; SaveBackupDir = 'save-backups'; Res = '1440'; Dlss = 'off'; FrameGen = 0; LayerSettings = @()
        AltLayerDir = ''; AltCacheDir = ''
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $kit 'kit-config.json') -Encoding utf8
    return $kit
}

# ---- 3. pull-request mode -------------------------------------------------------------------------------------------
$api = 'https://git.gtahub.st/api/v1/repos/TrustNo1/Darner'
# Staff logins whose "testcall-ok <commit>" counts. Part of the zip staff hand out; a pull request can't change it.
$staffLogins = @('TrustNo1', 'Jesper-A')
$toolsDir = Join-Path $here 'tools'

# Piped through ForEach-Object so a JSON array comes out as its items (PowerShell 5.1 returns it as one object[]).
function Get-Json([string]$path) { Invoke-RestMethod -UseBasicParsing -Uri "$api$path" -Headers @{ Accept = 'application/json' } -TimeoutSec 60 | ForEach-Object { $_ } }

function Select-Mode {
    if ($Pr) { return 'pr' }
    if ($Release) { return 'release' }
    Say ''
    Say 'What do you want to test?' Cyan
    Say '  1 = the Darner release in this zip: about 20 to 60 minutes, nothing more to download.'
    Say '  2 = a pull request against main (only ones staff approved for testing): builds Darner twice on this PC.'
    Say '      The first time it downloads build tools (about 3 GB) into the tools folder next to Darner Tester.cmd;'
    Say '      that first round can take 1 to 2 hours. Delete the tools folder later to remove them.'
    do { $a = (Read-Host 'Type 1 or 2').Trim() } while ($a -notin '1', '2')
    if ($a -eq '1') { 'release' } else { 'pr' }
}

# True when a staff login wrote "testcall-ok" with at least the first 7 characters of $sha (comment or review).
function Test-Marked([int]$n, [string]$sha) {
    $texts = @()
    foreach ($c in @(Get-Json "/issues/$n/comments?limit=50")) { if ($staffLogins -contains $c.user.login) { $texts += $c.body } }
    foreach ($r in @(Get-Json "/pulls/$n/reviews?limit=50")) { if ($staffLogins -contains $r.user.login) { $texts += $r.body } }
    foreach ($t in $texts) {
        if ("$t" -notmatch 'testcall-ok') { continue }
        foreach ($m in [regex]::Matches("$t", '\b[0-9a-f]{7,40}\b')) { if ($sha.StartsWith($m.Value)) { return $true } }
    }
    return $false
}

function Get-Done($cfg) { $f = Join-Path $cfg.Home 'tested.txt'; if (Test-Path -LiteralPath $f) { @(Get-Content -LiteralPath $f) } else { @() } }

# The pull requests waiting for a test: open, current commit marked testcall-ok by staff, not yet tested on this PC.
function Find-Work($cfg) {
    $done = Get-Done $cfg
    $pulls = if ($Pr) { @(Get-Json "/pulls/$Pr") } else { @(Get-Json '/pulls?state=open&limit=50') }
    $ok = @()
    foreach ($p in ($pulls | Sort-Object number)) {
        if ($p.state -ne 'open') { if ($Pr) { Say "PR #$Pr is not open." Yellow }; continue }
        $sha = $p.head.sha
        if ($done -contains $sha) { if ($Pr) { Say "PR #$Pr at $($sha.Substring(0,9)) was already tested on this PC." Yellow }; continue }
        if (Test-Marked $p.number $sha) { $ok += [pscustomobject]@{ Number = $p.number; Title = $p.title; Sha = $sha } }
        elseif ($Pr) { Say "PR #$Pr's current commit $($sha.Substring(0,9)) has no staff testcall-ok yet." Yellow }
    }
    if (-not $ok.Count) { return $null }
    if ($ok.Count -eq 1 -or $Pr) { return $ok[0] }
    Say 'Pull requests waiting for a test:' Cyan
    foreach ($w in $ok) { Say ("  #{0}  {1}" -f $w.Number, $w.Title) }
    do { $a = (Read-Host "Which one? (number, Enter = #$($ok[0].Number))").Trim().TrimStart('#') } while ($a -and -not ($ok | Where-Object { "$($_.Number)" -eq $a }))
    if (-not $a) { return $ok[0] }
    return ($ok | Where-Object { "$($_.Number)" -eq $a } | Select-Object -First 1)
}

function Get-Free([string]$path) { try { [Math]::Floor((Get-Volume -DriveLetter ([IO.Path]::GetPathRoot((Resolve-Path -LiteralPath $path).ProviderPath)).Substring(0, 1)).SizeRemaining / 1GB) } catch { 999 } }

# An existing Visual Studio / Build Tools C++ install, if any (then nothing of Microsoft's is downloaded).
function Test-SystemMsvc {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere)) { return $false }
    $p = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
    return [bool]"$p".Trim()
}

# Asks once what will be downloaded; returns $false when the user says no.
function Confirm-Tools([bool]$needMsvc) {
    $rust = Join-Path $toolsDir 'rust\cargo\bin\cargo.exe'
    $msvcEnv = Join-Path $toolsDir 'msvc\msvc-env.json'
    $list = @()
    if (-not (Test-Path -LiteralPath $rust)) { $list += '  - Rust (the Darner build''s language), about 600 MB, from static.rust-lang.org' }
    if ($needMsvc -and -not (Test-Path -LiteralPath $msvcEnv)) {
        $lic = & $script:py (Join-Path $here 'portable_msvc.py') (Join-Path $toolsDir 'msvc') --license 2>$null | Select-Object -Last 1
        $list += '  - Microsoft''s C++ compiler and Windows SDK as plain files, about 1.5 GB, from Microsoft''s Visual Studio servers.'
        $list += "    Microsoft's licence for them: $lic"
    }
    if (-not $list.Count) { return $true }
    Say ''
    Say "To build Darner, the tester downloads into $toolsDir :" Cyan
    $list | ForEach-Object { Say $_ }
    Say '  Nothing is installed into Windows and no settings change. Delete the tools folder to remove it all.' Cyan
    if ((Get-Free $here) -lt 8) { Stop-Tester "not enough free space next to the tester (about 8 GB needed for the tools)." }
    return (Ask-YesNo 'Download them now? (yes also means you accept the licences above)')
}

function Install-Rust {
    $rh = Join-Path $toolsDir 'rust'
    $env:RUSTUP_HOME = Join-Path $rh 'rustup'; $env:CARGO_HOME = Join-Path $rh 'cargo'
    $cargo = Join-Path $env:CARGO_HOME 'bin\cargo.exe'
    if (Test-Path -LiteralPath $cargo) { return $cargo }
    Say 'Getting a private Rust (once)...' Cyan
    $null = New-Item -ItemType Directory -Force -Path $rh
    $init = Join-Path $rh 'rustup-init.exe'
    Invoke-WebRequest -UseBasicParsing -Uri 'https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe' -OutFile $init
    & $init -y --no-modify-path --profile minimal --default-toolchain none | Out-Host
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $cargo)) { Stop-Tester 'Rust did not install into the tools folder (see the messages above).' }
    Remove-Item -LiteralPath $init
    return $cargo
}

# Puts the portable compiler into this process's PATH/INCLUDE/LIB (only for the builds this tester starts).
function Use-PortableMsvc {
    $dir = Join-Path $toolsDir 'msvc'
    $f = Join-Path $dir 'msvc-env.json'
    if (-not (Test-Path -LiteralPath $f)) {
        Say 'Getting Microsoft''s C++ compiler and Windows SDK (once, about 1.5 GB; this takes a while)...' Cyan
        & $script:py (Join-Path $here 'portable_msvc.py') $dir --accept | Out-Host
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $f)) { Stop-Tester 'the C++ compiler download did not finish (see the messages above); run again to retry.' }
    }
    $e = Get-Content -Raw -LiteralPath $f | ConvertFrom-Json
    foreach ($k in 'VCINSTALLDIR', 'VCToolsInstallDir', 'WindowsSdkDir', 'WindowsSDKVersion') { Set-Item "env:$k" $e.$k }
    $env:VSCMD_ARG_TGT_ARCH = 'x64'; $env:VSCMD_ARG_HOST_ARCH = 'x64'
    $env:PATH = (@($e.PATH) -join ';') + ';' + $env:PATH
    $env:INCLUDE = @($e.INCLUDE) -join ';'
    $env:LIB = @($e.LIB) -join ';'
}

# One commit's source from gtahub as a zip (no Git needed), unpacked into $dir. Returns the source folder.
function Get-Source([string]$sha, [string]$dir) {
    $mark = Join-Path $dir 'commit.txt'
    if ((Test-Path -LiteralPath $mark) -and (Get-Content -LiteralPath $mark -First 1) -eq $sha) { return (Join-Path $dir 'src') }
    if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
    $null = New-Item -ItemType Directory -Force -Path $dir
    $zip = Join-Path $dir 'src.zip'
    Say "Downloading the source at $($sha.Substring(0,9)) from gtahub..." Cyan
    Invoke-WebRequest -UseBasicParsing -Uri "$api/archive/$sha.zip" -OutFile $zip
    $tmp = Join-Path $dir 'x'
    Expand-Archive -LiteralPath $zip -DestinationPath $tmp
    $top = @(Get-ChildItem -LiteralPath $tmp -Directory) | Select-Object -First 1
    Move-Item -LiteralPath $top.FullName -Destination (Join-Path $dir 'src')
    Remove-Item -LiteralPath $zip, $tmp -Recurse -Force
    Set-Content -LiteralPath $mark -Value $sha
    return (Join-Path $dir 'src')
}

# Builds darner.exe (bench-remote) from $src into $layer\target\release; skipped when $layer already holds that commit.
function Build-Darner([string]$cargo, [string]$src, [string]$sha, [string]$name, [string]$layer) {
    $rel = Join-Path $layer 'target\release'
    $mark = Join-Path $rel 'build.txt'
    if ((Test-Path -LiteralPath $mark) -and ((Get-Content -LiteralPath $mark -First 1) -split ' ')[1] -eq $sha -and (Test-Path -LiteralPath (Join-Path $rel 'darner.exe'))) {
        Say "$name at $($sha.Substring(0,9)) is already built." Green; return
    }
    Say "Building $name (the first build takes a long time; later ones reuse most of it)..." Cyan
    $env:CARGO_TARGET_DIR = Join-Path $script:cfg.Home 'build'
    $env:DARNER_BUILD_NAME = $name
    Push-Location $src
    try {
        $tc = (Select-String -LiteralPath 'rust-toolchain.toml' -Pattern 'channel\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
        & (Join-Path (Split-Path $cargo) 'rustup.exe') toolchain install $tc --profile minimal --no-self-update | Out-Host
        & $cargo build --release --locked -p darner --features bench-remote | Out-Host
        if ($LASTEXITCODE -ne 0) { Stop-Tester "the build of $name failed (the messages above say why)." }
    } finally { Pop-Location; Remove-Item env:DARNER_BUILD_NAME -ErrorAction SilentlyContinue }
    $null = New-Item -ItemType Directory -Force -Path $rel
    Copy-Item -LiteralPath (Join-Path $env:CARGO_TARGET_DIR 'release\darner.exe') -Destination $rel -Force
    Set-Content -LiteralPath $mark -Value "$name $sha"
}

# Kit (from main's own source, without the tester) and config for a main-vs-PR round.
function Set-PrKit($cfg, [string]$mainSrc) {
    $kit = Join-Path $cfg.Home 'kit-pr'
    & robocopy (Join-Path $mainSrc 'tools\bench-kit') $kit /E /NFL /NDL /NJH /NJS /NP /XD tester | Out-Null
    if ($LASTEXITCODE -ge 8) { Stop-Tester 'could not copy the bench kit' }
    [ordered]@{
        GameExe = $cfg.GameExe; LayerDir = (Join-Path $cfg.Home 'layer-main'); CacheDir = (Join-Path $cfg.Home 'cache-main'); Python = $script:py
        ResultsDir = 'results'; SaveBackupDir = 'save-backups'; Res = '1440'; Dlss = 'off'; FrameGen = 0; LayerSettings = @()
        AltLayerDir = (Join-Path $cfg.Home 'layer-pr'); AltCacheDir = (Join-Path $cfg.Home 'cache-pr')
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $kit 'kit-config.json') -Encoding utf8
    return $kit
}

# ---- 4. runs ---------------------------------------------------------------------------------------------------------
function Get-Live($cfg) { [IO.Path]::Combine($env:LOCALAPPDATA, 'darner\data\7952987A\saves') }

# Background load while a run goes: every 5 s, CPU and GPU use and RAM of everything EXCEPT the title and Darner.
# Numbers only; no program names leave the PC. Stops when $stop exists; writes one CSV line per sample to $out.
$sampler = {
    param([string]$out, [string]$stop, [string[]]$ours)
    $cores = [Environment]::ProcessorCount
    while (-not (Test-Path -LiteralPath $stop)) {
        try {
            $ids = @(Get-Process -ErrorAction SilentlyContinue | Where-Object { $ours -contains $_.ProcessName } | ForEach-Object { $_.Id })
            $s = (Get-Counter -Counter '\Processor(_Total)\% Processor Time', '\Process(*)\% Processor Time', '\Process(*)\ID Process', '\GPU Engine(*engtype_3D)\Utilization Percentage' -ErrorAction SilentlyContinue).CounterSamples
            $total = ($s | Where-Object { $_.Path -like '*processor(_total)*' } | Select-Object -First 1).CookedValue
            $byInst = @{}; foreach ($x in ($s | Where-Object { $_.Path -like '*\id process' })) { $byInst[$x.InstanceName] = [int]$x.CookedValue }
            $oursCpu = ($s | Where-Object { $_.Path -like '*\% processor time' -and $_.Path -notlike '*processor(_total)*' -and $ids -contains $byInst[$_.InstanceName] } | Measure-Object CookedValue -Sum).Sum / $cores
            $gpu = $s | Where-Object { $_.Path -like '*gpu engine*' }
            $gpuOther = ($gpu | Where-Object { $_.InstanceName -match 'pid_(\d+)_' -and $ids -notcontains [int]$Matches[1] } | Measure-Object CookedValue -Sum).Sum
            $os = Get-CimInstance Win32_OperatingSystem
            $usedMb = ($os.TotalVisibleMemorySize - $os.FreePhysicalMemory) / 1KB
            $oursMb = if ($ids.Count) { (Get-Process -Id $ids -ErrorAction SilentlyContinue | Measure-Object WorkingSet64 -Sum).Sum / 1MB } else { 0 }
            '{0:F1},{1:F1},{2:F0}' -f [Math]::Max(0, $total - $oursCpu), $gpuOther, [Math]::Max(0, $usedMb - $oursMb) | Add-Content -LiteralPath $out
        } catch { }
        Start-Sleep -Seconds 5
    }
}

function Measure-Background([string]$file) {
    $rows = @(if (Test-Path -LiteralPath $file) { Get-Content -LiteralPath $file | ForEach-Object { , ($_ -split ',' | ForEach-Object { [double]$_ }) } })
    if (-not $rows.Count) { return $null }
    $col = { param($i) $v = @($rows | ForEach-Object { $_[$i] }); [ordered]@{ avg = [Math]::Round(($v | Measure-Object -Average).Average, 1); peak = [Math]::Round(($v | Measure-Object -Maximum).Maximum, 1) } }
    $cpu = & $col 0; $gpu = & $col 1; $ram = & $col 2
    # A run counts as disturbed when other programs kept the CPU over 15 % or the GPU over 5 % on average.
    [ordered]@{ samples = $rows.Count; other_cpu_pct = $cpu; other_gpu_pct = $gpu; other_ram_mb = $ram; disturbed = ($cpu.avg -gt 15 -or $gpu.avg -gt 5) }
}

# One bench run; returns the results2.csv rows it added (whole flight first) and the background load during it.
function Invoke-Bench([string]$kit, [string]$side) {
    $csv = Join-Path $kit 'results\results2.csv'
    $before = if (Test-Path -LiteralPath $csv) { @(Get-Content -LiteralPath $csv).Count } else { 0 }
    $a = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $kit 'tools\bench.ps1'), '-Restart')
    if ($side -eq 'pr') { $a += @('-Build', 'new') }
    $bgFile = Join-Path $kit 'results\background.csv'; $bgStop = "$bgFile.stop"
    Remove-Item -LiteralPath $bgFile, $bgStop -ErrorAction SilentlyContinue
    $ours = @([IO.Path]::GetFileNameWithoutExtension($script:cfg.GameExe), 'darner')
    $job = Start-Job -ScriptBlock $sampler -ArgumentList $bgFile, $bgStop, $ours
    $started = Get-Date
    try { & powershell.exe @a | ForEach-Object { Write-Host $_ } } finally { $null = New-Item -ItemType File -Force -Path $bgStop; $null = Wait-Job $job -Timeout 20; Remove-Job $job -Force }
    $code = $LASTEXITCODE
    $bg = Measure-Background $bgFile
    $rows = @()
    if (Test-Path -LiteralPath $csv) {
        $all = @(Import-Csv -LiteralPath $csv)
        $rows = @($all | Select-Object -Skip ([Math]::Max(0, $before - 1)))
    }
    # The per-frame record of this run, summarised by the kit's bench-report.py: the route's frames only (tagged rows).
    $report = $null
    $recDir = Join-Path $kit 'results\records'
    $rec = if (Test-Path -LiteralPath $recDir) { Get-ChildItem -LiteralPath $recDir -Filter '*.csv' -File | Where-Object { $_.LastWriteTime -ge $started -and $_.Name -ne 'segments.txt' } | Sort-Object LastWriteTime | Select-Object -Last 1 }
    if ($rec) {
        $rj = "$($rec.FullName).report.json"
        $seg = Join-Path $recDir 'segments.txt'
        $sa = @((Join-Path $kit 'tools\bench-report.py'), $rec.FullName, '--json', $rj); if (Test-Path -LiteralPath $seg) { $sa += @('--segments', $seg) }
        & $script:py @sa *> $null
        if (Test-Path -LiteralPath $rj) {
            $j = Get-Content -Raw -LiteralPath $rj | ConvertFrom-Json
            $g = if ($j.tagged) { $j.tagged } else { $j.whole }
            $f = $g.frame
            if ($f -and $f.frames) {
                $report = [ordered]@{
                    frames = $f.frames; seconds = [Math]::Round($f.duration_s, 1)
                    fps_avg = [Math]::Round($f.fps_overall, 1); fps_median = [Math]::Round($f.fps_median, 1)
                    fps_low_10pct = [Math]::Round($f.fps_slowest_tenth, 1); fps_low_1pct = $(if ($f.ft_p99) { [Math]::Round(1000 / $f.ft_p99, 1) } else { $null })
                    ft_median_ms = [Math]::Round($f.ft_median, 1); ft_p99_ms = [Math]::Round($f.ft_p99, 1); ft_worst_ms = [Math]::Round($f.ft_worst, 1)
                    over_50ms_pct = [Math]::Round(100 * $f.share_over_50ms, 2); memory = $g.memory
                }
            }
        }
    }
    $logDir = [IO.Path]::Combine($env:LOCALAPPDATA, 'darner\logs')
    $logs = @(if (Test-Path -LiteralPath $logDir) { Get-ChildItem -LiteralPath $logDir -File | Where-Object { $_.LastWriteTime -ge $started } | ForEach-Object { $_.FullName } })
    [pscustomobject]@{ Side = $side; Exit = $code; Rows = $rows; Background = $bg; Logs = $logs; Report = $report }
}

# ---- 5. the result ---------------------------------------------------------------------------------------------------
# Hardware only: no PC name, user name, serial numbers or paths.
function Get-Hardware {
    $os = Get-CimInstance Win32_OperatingSystem
    $cs = Get-CimInstance Win32_ComputerSystem
    [ordered]@{
        gpus = @(Get-CimInstance Win32_VideoController | Where-Object { $_.Name -notmatch 'Basic Display|Remote|Virtual' } |
            ForEach-Object { [ordered]@{ name = $_.Name; driver = $_.DriverVersion } })
        cpu = @(Get-CimInstance Win32_Processor | ForEach-Object { $_.Name.Trim() }) -join ' + '
        cores = (@(Get-CimInstance Win32_Processor) | Measure-Object NumberOfCores -Sum).Sum
        ram_gb = [Math]::Round($cs.TotalPhysicalMemory / 1GB, 1)
        windows = "$($os.Caption) build $($os.BuildNumber)"
    }
}

# Drive check (Jesper, 2026-12-06): type, connection, Windows' health status, and a short unbuffered speed test, for the
# drive with the title (read) and the drive with the work folder and shader cache (write). Model names only, no serials.
function Get-DriveInfo([string]$path) {
    try {
        $letter = ([IO.Path]::GetPathRoot((Resolve-Path -LiteralPath $path).ProviderPath)).Substring(0, 1)
        $part = Get-Partition -DriveLetter $letter -ErrorAction Stop
        $pd = Get-PhysicalDisk | Where-Object { $_.DeviceId -eq "$($part.DiskNumber)" } | Select-Object -First 1
        $vol = Get-Volume -DriveLetter $letter -ErrorAction Stop
        [ordered]@{
            media = "$($pd.MediaType)"; bus = "$($pd.BusType)"; health = "$($pd.HealthStatus)"; model = "$($pd.FriendlyName)"
            free_gb = [Math]::Round($vol.SizeRemaining / 1GB, 0); size_gb = [Math]::Round($vol.Size / 1GB, 0)
        }
    } catch { [ordered]@{ media = 'unknown' } }
}
# FILE_FLAG_NO_BUFFERING: Windows' file cache can't inflate the numbers. Sequential, 4 MB blocks, up to 1 GB each way.
$noBuf = [IO.FileOptions]0x20000000
function Measure-Read([string]$file, [long]$limit = 1GB) {
    $fs = $null
    try {
        $fs = New-Object IO.FileStream($file, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite, [int]4096, [IO.FileOptions]($noBuf -bor [IO.FileOptions]::SequentialScan))
        $buf = New-Object byte[] (4MB); $total = 0L
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while ($total -lt $limit) { $n = $fs.Read($buf, 0, $buf.Length); if ($n -le 0) { break }; $total += $n }
        $sw.Stop()
        if ($total -lt 64MB) { return $null }
        [Math]::Round($total / 1MB / $sw.Elapsed.TotalSeconds, 0)
    } catch { $null } finally { if ($fs) { $fs.Dispose() } }
}
function Measure-Write([string]$dir, [long]$size = 1GB) {
    $f = Join-Path $dir ('darner-drive-test-' + [guid]::NewGuid().ToString('N') + '.tmp'); $fs = $null
    try {
        $fs = New-Object IO.FileStream($f, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None, [int]4096, [IO.FileOptions]($noBuf -bor [IO.FileOptions]::WriteThrough))
        $buf = New-Object byte[] (4MB); (New-Object Random 1).NextBytes($buf); $total = 0L
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while ($total -lt $size) { $fs.Write($buf, 0, $buf.Length); $total += $buf.Length }
        $fs.Flush(); $sw.Stop()
        [Math]::Round($total / 1MB / $sw.Elapsed.TotalSeconds, 0)
    } catch { $null } finally { if ($fs) { $fs.Dispose() }; Remove-Item -LiteralPath $f -ErrorAction SilentlyContinue }
}
function Get-Drives($cfg) {
    Say 'Checking the drives (a few seconds)...' Cyan
    $gameDir = Split-Path -Parent $cfg.GameExe
    $game = Get-DriveInfo $gameDir
    $big = Get-ChildItem -LiteralPath $gameDir -Recurse -File -Filter '*.rpf' -ErrorAction SilentlyContinue | Sort-Object Length -Descending | Select-Object -First 1
    $game['read_mb_s'] = if ($big) { Measure-Read $big.FullName } else { $null }
    $work = Get-DriveInfo $cfg.Home
    $work['write_mb_s'] = if ($work.free_gb -ge 5) { Measure-Write $cfg.Home } else { $null }
    foreach ($d in @(@('title', $game), @('work folder', $work))) {
        $i = $d[1]
        if ($i.health -and $i.health -ne 'Healthy') { Say "Note: Windows reports the $($d[0]) drive as '$($i.health)'. Back up your files; results from this PC may be slower." Yellow }
        if ($i.media -eq 'HDD') { Say "Note: the $($d[0]) drive is a hard disk. Darner streams a lot from disk, so expect stutter; an SSD helps a lot." Yellow }
    }
    # Page file(s) (arcane/Carlton, 2026-12-06): which drive, size and peak use since boot; drive letters only.
    $tl = ([IO.Path]::GetPathRoot($gameDir)).Substring(0, 1).ToUpper()
    $pf = @(Get-CimInstance Win32_PageFileUsage -ErrorAction SilentlyContinue | ForEach-Object {
        $l = "$($_.Name)".Substring(0, 1).ToUpper()
        $info = Get-DriveInfo "$($l):\"
        [ordered]@{ drive_is = $(if ($l -eq $tl) { 'title drive' } else { 'other drive' }); media = $info.media; bus = $info.bus
            size_mb = [int]$_.AllocatedBaseSize; peak_mb = [int]$_.PeakUsage }
    })
    if (-not $pf.Count) { Say 'Note: this PC has no page file. Darner needs a lot of memory; Windows may close it when RAM runs out.' Yellow }
    [ordered]@{ title = $game; work = $work; pagefile = $pf }
}
function Format-Drive($d, [string]$what) {
    if (-not $d) { return 'unknown' }
    $speed = if ($d.read_mb_s) { "read $($d.read_mb_s) MB/s" } elseif ($d.write_mb_s) { "write $($d.write_mb_s) MB/s" } else { "$what not measured" }
    "$($d.media) $($d.bus), $($d.health), $speed, $($d.free_gb) GB free"
}

# Blanks what could identify the person in a log: the Windows user name, the PC name, the home folder.
function Hide-Personal([string]$text) {
    foreach ($s in @($env:USERPROFILE, $env:USERNAME, $env:COMPUTERNAME) | Where-Object { $_ -and $_.Length -ge 3 } | Sort-Object Length -Descending) {
        $text = [regex]::Replace($text, [regex]::Escape($s), '<hidden>', 'IgnoreCase')
    }
    return $text
}

# The card Darner actually ran on (owner, 2026-12-06: PCs with several GPUs listed them all). Darner logs it at start:
# "darner_gpu::host: host device on ... adapter=NVIDIA GeForce RTX 5070 own_memory_mb=...". The last run's line wins.
function Get-UsedGpu($runs) {
    $used = $null
    foreach ($run in $runs) { foreach ($l in $run.Logs) {
        $m = Select-String -LiteralPath $l -Pattern 'darner_gpu::host:.*\badapter=(.+?)\s+own_memory_mb=' -ErrorAction SilentlyContinue | Select-Object -Last 1
        if ($m) { $used = $m.Matches[0].Groups[1].Value.Trim() }
    } }
    return $used
}

# $main: @{ Commit; Version } of the main/release build. $work: the pull request (Number, Title, Sha, Build) or $null.
function Write-Result($cfg, $main, $runs, $work = $null) {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $dir = Join-Path $cfg.Home 'results'
    $null = New-Item -ItemType Directory -Force -Path $dir
    $name = if ($work) { "darner-test-pr$($work.Number)-$($work.Sha.Substring(0,9))-$stamp" } else { "darner-test-$($main.Version)-$stamp" }
    $keep = { param($r) $o = [ordered]@{}; foreach ($p in $r.PSObject.Properties) { if ($p.Name -notin 'record', 'build', 'cache', 'time') { $o[$p.Name] = $p.Value } }; $o }
    $result = [ordered]@{
        kind = 'darner-bench-result'; version = 1; tester = 3; tested_at_utc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
        main = [ordered]@{ commit = $main.Commit; build = $main.Version }
        pr = $(if ($work) { [ordered]@{ number = $work.Number; title = $work.Title; commit = $work.Sha; build = $work.Build } } else { $null })
        settings = [ordered]@{ resolution = '1440'; dlss = 'off'; frame_gen = 0; route = 'cam-city'; save = 'bench-base'; note = 'ray tracing and other F1 menu choices as saved on this PC' }
        hardware = $(($h = Get-Hardware); $h['gpu_used'] = (Get-UsedGpu $runs); $h['drives'] = $script:drives; $h)
        runs = @($runs | ForEach-Object -Begin { $i = 0 } -Process {
            # Counted: the second run of each build (release: run 2; pull request: runs 3 and 4 of main, PR, main, PR).
            $i++; [ordered]@{ n = $i; side = $_.Side; exit = $_.Exit; compared = ($i -gt ($runs.Count / 2)); score = $_.Report; background = $_.Background; parts = @($_.Rows | ForEach-Object { & $keep $_ }) } })
    }
    $json = Join-Path $dir "$name.json"
    $result | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $json -Encoding utf8
    # The runs' Darner logs, with the personal bits blanked, in one zip next to the result.
    $tmp = Join-Path $dir "$name-logs"
    $null = New-Item -ItemType Directory -Force -Path $tmp
    $k = 0
    foreach ($run in $runs) { $k++; foreach ($l in $run.Logs) {
        $t = Hide-Personal ([IO.File]::ReadAllText($l))
        [IO.File]::WriteAllText((Join-Path $tmp ("run{0}-{1}-{2}" -f $k, $run.Side, (Split-Path $l -Leaf))), $t)
    } }
    $zip = Join-Path $dir "$name-logs.zip"
    if (@(Get-ChildItem -LiteralPath $tmp).Count) { Compress-Archive -Path (Join-Path $tmp '*') -DestinationPath $zip -Force } else { $zip = '' }
    Remove-Item -LiteralPath $tmp -Recurse -Force
    return [pscustomobject]@{ Json = $json; Zip = $zip }
}

# Sends the result and the logs zip to the Darner team (a webhook into a staff-only channel; Mulder posts the scores).
function Send-Result($files) {
    Add-Type -AssemblyName System.Net.Http
    $hook = (Get-Content -LiteralPath (Join-Path $here 'send-to.txt') | Where-Object { $_ -match '^https://' } | Select-Object -First 1)
    if (-not $hook) { Say 'No send-to.txt next to the tester (it comes with the tester zip from staff); the files stay on this PC.' Yellow; return $false }
    $client = New-Object System.Net.Http.HttpClient
    $form = New-Object System.Net.Http.MultipartFormDataContent
    $payload = @{ content = 'darner-bench-result'; allowed_mentions = @{ parse = @() } } | ConvertTo-Json -Compress
    $form.Add((New-Object System.Net.Http.StringContent($payload, [Text.Encoding]::UTF8, 'application/json')), 'payload_json')
    $i = 0
    foreach ($f in @($files.Json, $files.Zip) | Where-Object { $_ }) {
        $bytes = New-Object System.Net.Http.ByteArrayContent(, [IO.File]::ReadAllBytes($f))
        $form.Add($bytes, "files[$i]", (Split-Path $f -Leaf)); $i++
    }
    try {
        $r = $client.PostAsync($hook, $form).Result
        if ($r.IsSuccessStatusCode) { return $true }
        Say "Sending failed: HTTP $([int]$r.StatusCode)." Yellow
    } catch { Say "Sending failed: $($_.Exception.Message)" Yellow }
    return $false
}

function Show-Result($files) {
    $json = $files.Json
    $r = Get-Content -Raw -LiteralPath $json | ConvertFrom-Json
    Say ''
    Say '==== Result ====' Green
    if ($r.pr) { Say "Tested: pull request #$($r.pr.number) '$($r.pr.title)' against main ($($r.main.build))" } else { Say "Tested: Darner $($r.main.build)" }
    $shown = @($r.hardware.gpus | Where-Object { -not $r.hardware.gpu_used -or $_.name -eq $r.hardware.gpu_used })
    if (-not $shown.Count) { $shown = @($r.hardware.gpus) }
    Say ("GPU: " + (($shown | ForEach-Object { "$($_.name) (driver $($_.driver))" }) -join ', '))
    Say "CPU: $($r.hardware.cpu), $($r.hardware.cores) cores; RAM: $($r.hardware.ram_gb) GB; $($r.hardware.windows)"
    if ($r.hardware.drives) {
        Say "Title drive: $(Format-Drive $r.hardware.drives.title 'read')"
        Say "Work drive:  $(Format-Drive $r.hardware.drives.work 'write')"
        $pfs = @($r.hardware.drives.pagefile)
        Say ("Page file:   " + $(if ($pfs.Count -and $pfs[0]) { ($pfs | ForEach-Object { "$($_.media) $($_.bus) ($($_.drive_is)), $($_.size_mb) MB, peak use $($_.peak_mb) MB" }) -join '; ' } else { 'none' }))
    }
    foreach ($run in $r.runs) {
        $sc = $run.score
        $fps = if ($sc) { "fps median $($sc.fps_median), 1% low $($sc.fps_low_1pct), p99 $($sc.ft_p99_ms) ms" } else { 'no numbers (run failed)' }
        $bgt = if ($run.background) { "  other programs: CPU $($run.background.other_cpu_pct.avg)%, GPU $($run.background.other_gpu_pct.avg)%" + $(if ($run.background.disturbed) { '  DISTURBED' } else { '' }) } else { '' }
        Say ("run {0} {1} {2} {3}{4}" -f $run.n, $(if ($run.side -eq 'pr') { 'PR  ' } else { 'main' }), $(if ($run.compared) { '(counted)' } else { '(warm-up, shaders)' }), $fps, $bgt)
    }
    if ($r.pr) {
        $m = @($r.runs | Where-Object { $_.compared -and $_.side -eq 'main' })[0].score; $p = @($r.runs | Where-Object { $_.compared -and $_.side -eq 'pr' })[0].score
        if ($m -and $p -and $m.fps_median) {
            $d = 100 * ($p.fps_median - $m.fps_median) / $m.fps_median
            $v = if ($d -ge 2) { 'FASTER' } elseif ($d -le -2) { 'SLOWER' } else { 'NO CHANGE' }
            Say ("Pull request vs main: {0} ({1:+0.0;-0.0} %, fps {2} -> {3})" -f $v, $d, $m.fps_median, $p.fps_median) Green
        }
    }
    Say ''
    Say "Result: $json" Cyan
    if ($files.Zip) { Say "Logs:   $($files.Zip) (Windows user name, PC name and home folder blanked)" Cyan }
    Say 'The result holds only the above plus the per-part numbers: no PC name, user name or folders.' Cyan
}

$notice = @'
==================================================================================================
 Darner one-click tester
 - Measures how Darner runs on your PC and sends the numbers to the Darner team. Nothing to build.
 - It takes a while, about 20 to 60 minutes depending on the PC: it runs the game twice on a fixed
   route. The first run loads and translates all the shaders (a warm-up, not counted); the second
   run is the one measured.
 - Leave the PC alone while it runs: close everything else first (browser, Discord/Fluxer, game
   launchers, overlays, recording or streaming software), don't game, stream or download meanwhile,
   and don't touch the mouse, keyboard or controller until it says Done. Other programs change the
   numbers; the tester measures them and marks a run DISTURBED when they used too much.
 - The Darner build in this zip is for TESTING ONLY: play with your normal Darner release.
 - At the end it shows the result and asks before sending it, with the run's logs (user name, PC name
   and home folder blanked), to the Darner team.
==================================================================================================
'@

# ---- the round -------------------------------------------------------------------------------------------------------
Say $notice Green
$cfg = Get-Config
$script:cfg = $cfg
$script:py = Test-Tools $cfg
$shipped = Get-Shipped
if (Get-Process -Name ([IO.Path]::GetFileNameWithoutExtension($cfg.GameExe)) -ErrorAction SilentlyContinue) { Stop-Tester 'the title is running: close it first.' }
$mode = Select-Mode
$work = $null
if ($mode -eq 'pr') {
    Say 'Looking for pull requests staff approved for testing...' Cyan
    $work = Find-Work $cfg
    if (-not $work) { Say 'No pull request is waiting for a test right now (none with a staff testcall-ok that this PC has not tested). Testing the release instead.' Yellow; $mode = 'release' }
}
if ($mode -eq 'pr') {
    $mainSha = (Get-Json '/branches/main').commit.id
    Say "Next: PR #$($work.Number) '$($work.Title)' at $($work.Sha.Substring(0,9)), against main $($mainSha.Substring(0,9))" Green
    $needMsvc = -not (Test-SystemMsvc)
    if ($DryRun) { Say "Dry run: nothing downloaded or built. C++ compiler: $(if ($needMsvc) { 'would be downloaded' } else { 'already on this PC' })." Yellow; exit 0 }
    if ((Get-Free $cfg.Home) -lt 25) { Stop-Tester "the work folder's drive needs about 25 GB free for two builds and their shader caches." }
    if (-not (Confirm-Tools $needMsvc)) { Stop-Tester 'the build tools were not downloaded, so a pull request can''t be built. Run again and choose 1 to test the release.' }
    $cargo = Install-Rust
    if ($needMsvc) { Use-PortableMsvc }
    $mainSrc = Get-Source $mainSha (Join-Path $cfg.Home 'src-main')
    $prSrc = Get-Source $work.Sha (Join-Path $cfg.Home 'src-pr')
    $mainName = "main-$($mainSha.Substring(0,9))"; $work | Add-Member -NotePropertyName Build -NotePropertyValue "pr$($work.Number)-$($work.Sha.Substring(0,9))" -Force
    Build-Darner $cargo $mainSrc $mainSha $mainName (Join-Path $cfg.Home 'layer-main')
    Build-Darner $cargo $prSrc $work.Sha $work.Build (Join-Path $cfg.Home 'layer-pr')
    $main = [pscustomobject]@{ Version = $mainName; Commit = $mainSha }
    $kit = Set-PrKit $cfg $mainSrc
    $sides = 'main', 'pr', 'main', 'pr'
} else {
    Say "Darner build to test: $($shipped.Version)" Green
    if ($DryRun) { Say 'Dry run: everything is in place; nothing started.' Yellow; exit 0 }
    $main = $shipped
    $kit = Set-Kit $cfg
    $sides = 'main', 'main'
}
if (-not (Test-Path -LiteralPath (Get-Live $cfg))) {
    $first = Set-Kit $cfg
    Say 'The title has never run through Darner on this PC. Starting it once: wait until you are in the world, then close it.' Yellow
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $first 'tools\play.ps1') -RamGB 0
    $null = Read-Host 'Press Enter once you have closed the title'
    if (-not (Test-Path -LiteralPath (Get-Live $cfg))) { Stop-Tester 'the title''s save folder still does not exist; play until the world has loaded, then try again.' }
}
$long = if ($work) { 'about 40 to 120 minutes: 4 runs' } else { 'about 20 to 60 minutes' }
$null = Read-Host "Close everything else now, then press Enter to start ($long; hands off until it says Done)"
$script:drives = Get-Drives $cfg
$n = 0
$runs = @($sides | ForEach-Object {
    $n++
    $what = if ($_ -eq 'pr') { "PR #$($work.Number)" } elseif ($work) { 'main' } else { 'the release' }
    Say ("-- run {0} of {1}: {2}, {3}" -f $n, $sides.Count, $what, $(if ($n -le $sides.Count / 2) { 'warm-up (loads the shaders, not counted)' } else { 'the measured run' })) Cyan
    Invoke-Bench $kit $_
})
$files = Write-Result $cfg $main $runs $work
if ($work) { Add-Content -LiteralPath (Join-Path $cfg.Home 'tested.txt') -Value $work.Sha }
Show-Result $files
if (Ask-YesNo 'Send this result and the logs to the Darner team?') {
    if (Send-Result $files) { Say 'Sent. Thank you: Mulder adds your score to #benchmark-results.' Green } else { Say 'Not sent; the files are kept above.' Yellow }
}
Say 'Done.' Green
