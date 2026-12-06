# The one-click tester (README.md next to this file). Double-click "Darner Tester.cmd"; no AI and no command line needed.
#
# What one round does:
#   1. first time only: asks for the title's executable and a work folder, checks git, Rust, Python (numpy), clones Darner;
#   2. picks the work: the oldest open pull request whose CURRENT commit a staff member marked safe to test
#      ("testcall-ok" plus that commit's hash in a review or comment on gtahub, by a login in staff.txt) and that this PC
#      has not tested yet; with none, nothing is built (or, with -Main, main alone is measured);
#   3. builds main and that commit side by side (two folders, two caches) with --features bench-remote;
#   4. runs the bench kit four times, main / PR / main / PR, each from the kit's shipped save (bench.ps1 -Restart);
#      the first run of a new darner.exe translates shaders and is slow, so the second run of each side is the one compared;
#   5. writes a result file (hardware + numbers, nothing that identifies the person or the PC) and shows it.
#
# Options: -DryRun (checks and picks, builds and runs nothing), -Pr <number> (that pull request, still only if marked),
#          -Main (no pull request: two runs of main), -Loop (keep going until no marked commit is left), -Setup (ask again).
# The title must be closed, and the PC left alone, while it runs (about 20 minutes per pull request plus the builds).
param([switch]$DryRun, [int]$Pr = 0, [switch]$Main, [switch]$Loop, [switch]$Setup)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$api = 'https://git.gtahub.st/api/v1/repos/TrustNo1/Darner'
$repoUrl = 'https://git.gtahub.st/TrustNo1/Darner.git'
$cfgFile = Join-Path $env:LOCALAPPDATA 'darner-tester\tester.json'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

function Say([string]$t, [string]$c = 'Gray') { Write-Host $t -ForegroundColor $c }
function Stop-Tester([string]$why) { Say "STOPPED: $why" Red; Say 'Nothing more was done.' Red; exit 1 }
function Ask-YesNo([string]$q) { do { $a = (Read-Host "$q [y/n]").Trim().ToLower() } while ($a -notin 'y', 'n', 'yes', 'no'); return $a.StartsWith('y') }

# ---- 1. set-up -------------------------------------------------------------------------------------------------------
# True when the path is Darner (or another translator) rather than the title: the bench kit starts the title through the
# freshly built darner.exe, so it needs the title's own executable (the owner's first real run, 2026-12-06, gave darner.exe).
function Test-NotTitle([string]$exe) { [IO.Path]::GetFileName("$exe") -match '^(darner|victory|larp|xcl).*\.exe$' }

function Get-Config {
    if ((Test-Path -LiteralPath $cfgFile) -and -not $Setup) {
        $saved = Get-Content -Raw -LiteralPath $cfgFile | ConvertFrom-Json
        if (-not (Test-NotTitle $saved.GameExe)) { return $saved }
        Say "The saved executable is Darner itself ($($saved.GameExe)), not the title's own .exe: asking again." Yellow
    }
    Say 'First run: two questions, asked once (saved in %LOCALAPPDATA%\darner-tester\tester.json).' Cyan
    do {
        $exe = (Read-Host "Full path of the title's own executable (the game's .exe that Darner starts, not darner.exe)").Trim('" ')
        if ($exe -and (Test-NotTitle $exe)) { Say 'That is Darner itself. Give the title''s own .exe from the game folder, the one Darner starts.' Yellow; $exe = '' }
    } while (-not ($exe -and (Test-Path -LiteralPath $exe -PathType Leaf)))
    $default = 'C:\darner-tester'
    $home2 = (Read-Host "Work folder for the builds, caches and results, about 30 GB (Enter = $default)").Trim('" ')
    if (-not $home2) { $home2 = $default }
    if ($home2 -match '[ ,]') { Stop-Tester 'the work folder path must have no spaces and no commas (the bench kit needs that).' }
    $c = [pscustomobject]@{ GameExe = $exe; Home = $home2 }
    $null = New-Item -ItemType Directory -Force -Path (Split-Path $cfgFile), $home2
    $c | ConvertTo-Json | Set-Content -LiteralPath $cfgFile -Encoding utf8
    return $c
}

function Test-Tools($cfg) {
    $bad = @()
    if (-not (Get-Command git -ErrorAction SilentlyContinue)) { $bad += 'git is not installed: https://git-scm.com/download/win' }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { $bad += 'Rust is not installed: https://rustup.rs (and the Visual Studio C++ build tools it asks for)' }
    $py = $null
    foreach ($p in 'python', 'py') { if (Get-Command $p -ErrorAction SilentlyContinue) { $py = $p; break } }
    if (-not $py) { $bad += 'Python 3 is not installed: https://www.python.org/downloads/ (tick "Add python.exe to PATH")' }
    elseif (-not $DryRun) {
        & $py -c 'import numpy' 2>$null
        if ($LASTEXITCODE -ne 0) {
            if (Ask-YesNo 'Python has no numpy, which the bench report needs. Install numpy and pillow now with pip?') { & $py -m pip install --user numpy pillow }
            & $py -c 'import numpy' 2>$null
            if ($LASTEXITCODE -ne 0) { $bad += 'numpy is still missing: python -m pip install numpy pillow' }
        }
    }
    if (-not (Test-Path -LiteralPath $cfg.GameExe)) { $bad += "the title's executable is gone: $($cfg.GameExe) (run with -Setup)" }
    if ($bad.Count) { $bad | ForEach-Object { Say "MISSING: $_" Yellow }; Stop-Tester 'install the missing pieces, then double-click again.' }
    return $py
}

function Invoke-Git { & git @args; if ($LASTEXITCODE -ne 0) { Stop-Tester "git $($args -join ' ') failed" } }

# The clone (main) and the worktree for the tested commit, both under the work folder.
function Update-Trees($cfg) {
    $repo = Join-Path $cfg.Home 'main'
    if (-not (Test-Path -LiteralPath (Join-Path $repo '.git'))) { Say 'Cloning Darner (once)...' Cyan; Invoke-Git -c core.longpaths=true clone --quiet $repoUrl $repo; Invoke-Git -C $repo config core.longpaths true }
    Invoke-Git -C $repo fetch --quiet origin main
    Invoke-Git -C $repo checkout --quiet --detach origin/main
    return $repo
}

# ---- 2. what to test -------------------------------------------------------------------------------------------------
function Get-Json([string]$path) { Invoke-RestMethod -Uri "$api$path" -Headers @{ Accept = 'application/json' } -TimeoutSec 60 }

# The staff logins whose "testcall-ok <hash>" counts: staff.txt from main (not this copy), so a pull request cannot add itself.
function Get-Staff([string]$repo) {
    $f = Join-Path $repo 'tools\bench-kit\tester\staff.txt'
    # Until the tester is on main: the copy handed out with it by staff (a pull request cannot change that copy).
    if (-not (Test-Path -LiteralPath $f)) { $f = Join-Path $here 'staff.txt' }
    if (-not (Test-Path -LiteralPath $f)) { Stop-Tester 'no staff list (tools\bench-kit\tester\staff.txt on main, or next to tester.ps1)' }
    @(Get-Content -LiteralPath $f | ForEach-Object { $_.Trim() } | Where-Object { $_ -and -not $_.StartsWith('#') })
}

# True when a staff login wrote "testcall-ok" together with at least the first 7 characters of $sha (review or comment).
function Test-Marked([int]$n, [string]$sha, $staff) {
    $texts = @()
    foreach ($c in @(Get-Json "/issues/$n/comments?limit=50")) { if ($staff -contains $c.user.login) { $texts += $c.body } }
    foreach ($r in @(Get-Json "/pulls/$n/reviews?limit=50")) { if ($staff -contains $r.user.login) { $texts += $r.body } }
    foreach ($t in $texts) {
        if ("$t" -notmatch 'testcall-ok') { continue }
        foreach ($m in [regex]::Matches("$t", '\b[0-9a-f]{7,40}\b')) { if ($sha.StartsWith($m.Value)) { return $true } }
    }
    return $false
}

function Get-Done($cfg) { $f = Join-Path $cfg.Home 'tested.txt'; if (Test-Path -LiteralPath $f) { @(Get-Content -LiteralPath $f) } else { @() } }

function Find-Work($cfg, $staff) {
    $done = Get-Done $cfg
    $pulls = if ($Pr) { @(Get-Json "/pulls/$Pr") } else { @(Get-Json '/pulls?state=open&limit=50&sort=oldest') }
    foreach ($p in ($pulls | Sort-Object number)) {
        if ($p.state -ne 'open') { continue }
        $sha = $p.head.sha
        if ($done -contains $sha) { if ($Pr) { Say "PR #$($p.number) at $($sha.Substring(0,9)) was already tested on this PC." Yellow }; continue }
        if (Test-Marked $p.number $sha $staff) { return [pscustomobject]@{ Number = $p.number; Title = $p.title; Sha = $sha; Labels = @($p.labels | ForEach-Object { $_.name }) } }
        elseif ($Pr) { Say "PR #$Pr's current commit $($sha.Substring(0,9)) has no staff testcall-ok yet, so it is not built." Yellow }
    }
    return $null
}

function Update-PrTree($cfg, [string]$repo, $work) {
    $tree = Join-Path $cfg.Home 'pr'
    Invoke-Git -C $repo fetch --quiet origin "refs/pull/$($work.Number)/head"
    $got = (& git -C $repo rev-parse FETCH_HEAD).Trim()
    if ($got -ne $work.Sha) { Stop-Tester "PR #$($work.Number) moved while starting (now $($got.Substring(0,9))); the new commit needs its own testcall-ok." }
    if (-not (Test-Path -LiteralPath (Join-Path $tree '.git'))) { Invoke-Git -C $repo worktree add --quiet --detach $tree $work.Sha }
    else { Invoke-Git -C $tree checkout --quiet --force --detach $work.Sha }
    return $tree
}

# ---- 3. builds -------------------------------------------------------------------------------------------------------
function Build-Darner([string]$tree, [string]$what) {
    Say "Building $what (the first build takes a while)..." Cyan
    Push-Location $tree
    try {
        & cargo build --release --locked -p darner --features bench-remote
        if ($LASTEXITCODE -ne 0) { Stop-Tester "the build of $what failed (the messages above say why)" }
        if ([Environment]::OSVersion.Version.Build -lt 22000 -and (Test-Path 'Get-D3D12.cmd') -and -not (Test-Path 'target\release\D3D12')) { & cmd /c Get-D3D12.cmd }
    } finally { Pop-Location }
}

# ---- 4. runs ---------------------------------------------------------------------------------------------------------
# The kit copy outside the repository (the kit refuses to run inside it), configured for this round.
function Set-Kit($cfg, [string]$repo, [string]$prTree) {
    $kit = Join-Path $cfg.Home 'kit'
    & robocopy (Join-Path $repo 'tools\bench-kit') $kit /E /NFL /NDL /NJH /NJS /NP /XD tester | Out-Null
    if ($LASTEXITCODE -ge 8) { Stop-Tester 'could not copy the bench kit' }
    [ordered]@{
        GameExe = $cfg.GameExe; LayerDir = $repo; CacheDir = (Join-Path $cfg.Home 'cache-main'); Python = $script:py
        ResultsDir = 'results'; SaveBackupDir = 'save-backups'; Res = '1440'; Dlss = 'off'; FrameGen = 0; LayerSettings = @()
        AltLayerDir = $(if ($prTree) { $prTree } else { '' }); AltCacheDir = $(if ($prTree) { Join-Path $cfg.Home 'cache-pr' } else { '' })
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $kit 'kit-config.json') -Encoding utf8
    return $kit
}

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

# Blanks what could identify the person in a log: the Windows user name, the PC name, the home folder.
function Hide-Personal([string]$text) {
    foreach ($s in @($env:USERPROFILE, $env:USERNAME, $env:COMPUTERNAME) | Where-Object { $_ -and $_.Length -ge 3 } | Sort-Object Length -Descending) {
        $text = [regex]::Replace($text, [regex]::Escape($s), '<hidden>', 'IgnoreCase')
    }
    return $text
}

function Get-BuildVersion([string]$tree) { (& git -C $tree describe --tags --always 2>$null | Select-Object -First 1) }

function Write-Result($cfg, $work, [string]$mainSha, $runs, [string]$repo, [string]$prTree) {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $dir = Join-Path $cfg.Home 'results'
    $null = New-Item -ItemType Directory -Force -Path $dir
    $name = if ($work) { "darner-test-pr$($work.Number)-$($work.Sha.Substring(0,9))-$stamp" } else { "darner-test-main-$($mainSha.Substring(0,9))-$stamp" }
    $keep = { param($r) $o = [ordered]@{}; foreach ($p in $r.PSObject.Properties) { if ($p.Name -notin 'record', 'build', 'cache', 'time') { $o[$p.Name] = $p.Value } }; $o }
    $result = [ordered]@{
        kind = 'darner-bench-result'; version = 1; tester = 1; tested_at_utc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
        main = [ordered]@{ commit = $mainSha; build = (Get-BuildVersion $repo) }
        pr = $(if ($work) { [ordered]@{ number = $work.Number; title = $work.Title; commit = $work.Sha; build = (Get-BuildVersion $prTree) } } else { $null })
        settings = [ordered]@{ resolution = '1440'; dlss = 'off'; frame_gen = 0; route = 'cam-city'; save = 'bench-base'; note = 'ray tracing and other F1 menu choices as saved on this PC' }
        hardware = Get-Hardware
        runs = @($runs | ForEach-Object -Begin { $i = 0 } -Process {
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
    Say ("Tested: " + $(if ($r.pr) { "PR #$($r.pr.number) ($($r.pr.build)) against main ($($r.main.build))" } else { "main ($($r.main.build))" }))
    Say ("GPU: " + (($r.hardware.gpus | ForEach-Object { "$($_.name) (driver $($_.driver))" }) -join ', '))
    Say "CPU: $($r.hardware.cpu), $($r.hardware.cores) cores; RAM: $($r.hardware.ram_gb) GB; $($r.hardware.windows)"
    foreach ($run in $r.runs) {
        $sc = $run.score
        $fps = if ($sc) { "fps median $($sc.fps_median), 1% low $($sc.fps_low_1pct), p99 $($sc.ft_p99_ms) ms" } else { 'no numbers (run failed)' }
        $bgt = if ($run.background) { "  other programs: CPU $($run.background.other_cpu_pct.avg)%, GPU $($run.background.other_gpu_pct.avg)%" + $(if ($run.background.disturbed) { '  DISTURBED' } else { '' }) } else { '' }
        Say ("run {0} {1,-4} {2} {3}{4}" -f $run.n, $run.side, $(if ($run.compared) { '(compared)' } else { '(warm-up) ' }), $fps, $bgt)
    }
    Say ''
    Say "Result: $json" Cyan
    if ($files.Zip) { Say "Logs:   $($files.Zip) (Windows user name, PC name and home folder blanked)" Cyan }
    Say 'The result holds only the above plus the per-part numbers: no PC name, user name or folders.' Cyan
}

$notice = @'
==================================================================================================
 Darner one-click tester
 - The builds it makes are for TESTING ONLY, not for playing: use your normal Darner release to play.
 - Leave the PC alone while it runs: close everything else first (browser, Discord/Fluxer, game
   launchers, overlays, recording or streaming software), don't game, stream or download meanwhile,
   and don't touch the mouse, keyboard or controller until it says Done. Other programs change the
   numbers; the tester measures them and marks a run DISTURBED when they used too much.
 - It takes a long time, from under an hour to a few hours depending on the PC: it builds Darner
   (twice for a pull request), then runs the game 4 times (main, PR, main, PR; 2 runs of main when
   no PR is waiting). The first run of each build loads and translates all the shaders, so it is
   a warm-up and is not counted; the second run of each build is the one compared.
 - It builds only pull requests a staff member checked and marked safe to test.
 - At the end it shows the result and asks before sending it, with the run's logs (user name, PC name
   and home folder blanked), to the Darner team.
==================================================================================================
'@

# ---- the round -------------------------------------------------------------------------------------------------------
Say $notice Green
$cfg = Get-Config
$script:cfg = $cfg
$script:py = Test-Tools $cfg
if (Get-Process -Name ([IO.Path]::GetFileNameWithoutExtension($cfg.GameExe)) -ErrorAction SilentlyContinue) { Stop-Tester 'the title is running: close it first.' }
do {
    $repo = Update-Trees $cfg
    $mainSha = (& git -C $repo rev-parse HEAD).Trim()
    $work = if ($Main) { $null } else { Find-Work $cfg (Get-Staff $repo) }
    if (-not $work -and -not $Main) {
        Say 'No pull request is waiting for a test (none marked testcall-ok that this PC has not tested).' Green
        if ($Pr -or $Loop) { Say 'Nothing to do.' Green; break }
        # A plain double-click still gives a useful number: main on this PC.
        Say 'Measuring main on this PC instead (two runs).' Green
    }
    Say $(if ($work) { "Next: PR #$($work.Number) '$($work.Title)' at $($work.Sha.Substring(0,9)), against main $($mainSha.Substring(0,9))" } else { "Next: main $($mainSha.Substring(0,9)) alone" }) Green
    if ($DryRun) { Say 'Dry run: nothing built or started.' Yellow; break }
    if (-not (Test-Path -LiteralPath (Get-Live $cfg))) {
        Say 'The title has never run through Darner on this PC. Starting it once: wait until you are in the world, then close it.' Yellow
        Build-Darner $repo 'main'
        $kit = Set-Kit $cfg $repo ''
        & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $kit 'tools\play.ps1') -RamGB 0
        $null = Read-Host 'Press Enter once you have closed the title'
        if (-not (Test-Path -LiteralPath (Get-Live $cfg))) { Stop-Tester 'the title''s save folder still does not exist; play until the world has loaded, then try again.' }
    }
    $prTree = if ($work) { Update-PrTree $cfg $repo $work } else { '' }
    Build-Darner $repo 'main'
    if ($prTree) { Build-Darner $prTree "PR #$($work.Number)" }
    $kit = Set-Kit $cfg $repo $prTree
    Say "Benchmarking: $($(if ($work) { 4 } else { 2 })) runs. The first run of each build loads the shaders (a warm-up, not counted). Do not use the mouse, keyboard or controller until it says Done." Yellow
    $sides = if ($work) { 'main', 'pr', 'main', 'pr' } else { 'main', 'main' }
    $runs = @($sides | ForEach-Object { Say "-- run: $_" Cyan; Invoke-Bench $kit $_ })
    $files = Write-Result $cfg $work $mainSha $runs $repo $prTree
    if ($work) { Add-Content -LiteralPath (Join-Path $cfg.Home 'tested.txt') -Value $work.Sha }
    Show-Result $files
    $ask = $true
    if ($cfg.PSObject.Properties.Name -contains 'AlwaysSend' -and $cfg.AlwaysSend) { $ask = $false }
    $send = if ($ask) { Ask-YesNo 'Send this result and the logs to the Darner team?' } else { $true }
    if ($send) {
        if (Send-Result $files) { Say 'Sent. Thank you: Mulder adds your score to the results post.' Green } else { Say 'Not sent; the files are kept above.' Yellow }
        if ($ask -and $Loop -and (Ask-YesNo 'Send the next results without asking (for unattended loops)?')) {
            $cfg | Add-Member -NotePropertyName AlwaysSend -NotePropertyValue $true -Force
            $cfg | ConvertTo-Json | Set-Content -LiteralPath $cfgFile -Encoding utf8
        }
    }
    if ($Pr -or $Main -or -not $work) { break }
} while ($Loop)
Say 'Done.' Green
