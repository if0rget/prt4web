# End-to-end smoke test (Windows). Counterpart of scripts/ci-e2e.sh.
#
# Starts the agent, requests a token, renders a Chinese HTML body and a template through
# /v1/preview, checks the paper size with pdfinfo, and lists printers with GET /v1/printers.
# It NEVER submits a print job. It stops only the agent process it started, and removes its temp dir.
#
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File scripts\ci-e2e.ps1 [-Agent <path to prt4web-agent.exe>]
# -Agent defaults to the debug build (target\debug). CI also runs it against the exe installed by the NSIS installer.
# Run it from a repository checkout either way: pdfinfo is run with cargo from the repository root.
# Works in Windows PowerShell 5.1 and pwsh 7. Keep this file ASCII-only: Chinese text is built from code points.
param([string]$Agent)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Agent) { $Agent = Join-Path $root 'target\debug\prt4web-agent.exe' }
$origin = 'http://localhost:5500'
$pageW = 100
$pageH = 150
$ports = 17521, 17522, 17523

Add-Type -AssemblyName System.Net.Http
$work = Join-Path ([IO.Path]::GetTempPath()) ('prt4web-e2e-' + [Guid]::NewGuid().ToString('N'))
$proc = $null
$http = $null
$prevHome = $env:PRT4WEB_HOME

function Fail([string]$msg) { throw "FAILED: $msg" }

# "Chinese print test" etc. from code points, so the script survives any file encoding.
function Cn([int[]]$codes) { -join ($codes | ForEach-Object { [char]$_ }) }

function Send([string]$method, [string]$url, [string]$token, [string]$json) {
  $req = New-Object System.Net.Http.HttpRequestMessage ([System.Net.Http.HttpMethod]::new($method), $url)
  [void]$req.Headers.TryAddWithoutValidation('Origin', $origin)
  if ($token) { [void]$req.Headers.TryAddWithoutValidation('Authorization', "Bearer $token") }
  if ($json) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($json)  # explicit UTF-8 bytes, no BOM
    $content = New-Object System.Net.Http.ByteArrayContent (,$bytes)
    $content.Headers.ContentType = New-Object System.Net.Http.Headers.MediaTypeHeaderValue 'application/json'
    $req.Content = $content
  }
  $resp = $http.SendAsync($req).GetAwaiter().GetResult()
  $body = $resp.Content.ReadAsByteArrayAsync().GetAwaiter().GetResult()
  [pscustomobject]@{ Status = [int]$resp.StatusCode; Body = $body }
}

function BodyText($r) { [Text.Encoding]::UTF8.GetString($r.Body) }

function CheckPdf([string]$what, $r, [string]$file) {
  Write-Host ("{0}: HTTP {1}, {2} bytes" -f $what, $r.Status, $r.Body.Length)
  if ($r.Status -ne 200) { Fail "$what did not return a PDF: $(BodyText $r)" }
  [IO.File]::WriteAllBytes($file, $r.Body)
  if ($r.Body.Length -lt 5 -or [Text.Encoding]::ASCII.GetString($r.Body, 0, 5) -ne '%PDF-') { Fail "$what body is not a PDF" }
  Push-Location $root
  try { $info = (& cargo run -q -p pdfinfo -- $file | Out-String).Trim() } finally { Pop-Location }
  if ($LASTEXITCODE -ne 0) { Fail "pdfinfo failed: $info" }
  Write-Host "pdfinfo: $info"
  if ($info -notmatch 'pages=(\d+) size_mm=([0-9.]+)x([0-9.]+)') { Fail "cannot parse pdfinfo output: $info" }
  $inv = [Globalization.CultureInfo]::InvariantCulture
  $w = [double]::Parse($Matches[2], $inv)
  $h = [double]::Parse($Matches[3], $inv)
  if ([Math]::Abs($w - $pageW) -gt 0.5 -or [Math]::Abs($h - $pageH) -gt 0.5) {
    Fail "$what paper is $w x $h mm, expected $pageW x $pageH mm (tolerance 0.5 mm)"
  }
  Write-Host "ok: $what is $w x $h mm"
}

try {
  if (-not (Test-Path -LiteralPath $Agent)) { Fail "agent not found: $Agent (build it: pnpm --filter agent tauri build --debug --no-bundle)" }
  $running = @(Get-Process -Name 'prt4web-agent' -ErrorAction SilentlyContinue)
  if ($running.Count -gt 0) { Fail "an agent is already running (PID $($running.Id -join ', ')); the agent is single-instance, quit it first" }
  foreach ($p in $ports) {
    $busy = Get-NetTCPConnection -State Listen -LocalPort $p -ErrorAction SilentlyContinue
    if ($busy) { Fail "port $p is already in use (PID $($busy.OwningProcess -join ', '))" }
  }

  Write-Host '== environment'
  Write-Host "PowerShell $($PSVersionTable.PSVersion)"

  $homeDir = Join-Path $work 'home'
  $config = Join-Path $homeDir 'config'
  New-Item -ItemType Directory -Force -Path $config | Out-Null
  [IO.File]::WriteAllText((Join-Path $config 'allowed-origins.json'), ('{"origins":["' + $origin + '"]}'), (New-Object Text.UTF8Encoding $false))
  $env:PRT4WEB_HOME = $homeDir

  Write-Host "== starting agent: $Agent"
  $log = Join-Path $work 'agent.err.log'
  $proc = Start-Process -FilePath $Agent -PassThru -WindowStyle Hidden `
    -RedirectStandardOutput (Join-Path $work 'agent.out.log') -RedirectStandardError $log
  $port = $null
  $started = Cn 0x672C, 0x5730, 0x670D, 0x52A1, 0x5DF2, 0x542F, 0x52A8
  for ($i = 0; $i -lt 120 -and -not $port; $i++) {
    if ($proc.HasExited) { Fail "agent exited (code $($proc.ExitCode)): $(Get-Content -Raw -Encoding UTF8 $log)" }
    if (Test-Path $log) {
      $text = Get-Content -Raw -Encoding UTF8 $log
      if ($text -and $text -match ([regex]::Escape($started) + '.{1,3}http://127\.0\.0\.1:(\d+)')) { $port = $Matches[1] }
    }
    if (-not $port) { Start-Sleep -Milliseconds 500 }
  }
  if (-not $port) { Fail "no server port seen in 60 s: $(Get-Content -Raw -Encoding UTF8 $log)" }
  $base = "http://127.0.0.1:$port"
  Write-Host "agent port: $port"

  $http = New-Object System.Net.Http.HttpClient
  $http.Timeout = [TimeSpan]::FromSeconds(120)

  Write-Host '== ping'
  $r = Send 'GET' "$base/v1/ping" $null $null
  if ($r.Status -ne 200) { Fail "ping returned HTTP $($r.Status)" }
  Write-Host (BodyText $r)

  Write-Host '== token'
  $r = Send 'POST' "$base/v1/auth/request" $null $null
  if ($r.Status -ne 200) { Fail "token request returned HTTP $($r.Status): $(BodyText $r)" }
  $token = (BodyText $r | ConvertFrom-Json).token
  if (-not $token) { Fail 'no token in response' }
  Write-Host "got token ($($token.Length) chars)"

  Write-Host "== preview Chinese HTML (${pageW}x${pageH} mm)"
  $title = Cn 0x4E2D, 0x6587, 0x6253, 0x5370, 0x6D4B, 0x8BD5
  $line = (Cn 0x6536, 0x8D27, 0x4EBA, 0xFF1A, 0x5F20, 0x4E09) + ' 138-0000-0000'
  $html = "<!doctype html><meta charset=utf-8><h1>$title</h1><p>$line</p>"
  $body = @{ content = @{ kind = 'html'; html = $html; page = @{ width = $pageW; height = $pageH; marginMm = 5 } } } | ConvertTo-Json -Depth 10 -Compress
  $r = Send 'POST' "$base/v1/preview" $token $body
  CheckPdf 'html preview' $r (Join-Path $work 'html.pdf')

  Write-Host "== preview template (${pageW}x${pageH} mm)"
  $item = @{ type = 'text'; x = 5; y = 5; width = 60; height = 10; text = $title; fontSize = 14 }
  $tpl = @{ content = @{ kind = 'template'; template = @{ version = 1; page = @{ width = $pageW; height = $pageH }; items = @(
    @{ type = 'rect'; x = 5; y = 20; width = 20; height = 10 }, $item) } } } | ConvertTo-Json -Depth 10 -Compress
  $r = Send 'POST' "$base/v1/preview" $token $tpl
  CheckPdf 'template preview' $r (Join-Path $work 'template.pdf')

  Write-Host '== list printers (no print job is submitted)'
  $r = Send 'GET' "$base/v1/printers" $token $null
  if ($r.Status -ne 200) { Fail "GET /v1/printers returned HTTP $($r.Status): $(BodyText $r)" }
  Write-Host (BodyText $r)

  Write-Host 'PASSED: HTML and template previews have the expected paper size; printers listed'
}
catch {
  Write-Host "$_" -ForegroundColor Red
  if ($proc -and (Test-Path "$work\agent.err.log")) { Write-Host '--- agent log ---'; Get-Content -Encoding UTF8 "$work\agent.err.log" }
  $failed = $true
}
finally {
  if ($http) { $http.Dispose() }
  if ($proc) {
    # Only the process we started (and its WebView2 children), by PID.
    & taskkill.exe /T /F /PID $proc.Id 2>&1 | Out-Null
    [void]$proc.WaitForExit(15000)
  }
  $env:PRT4WEB_HOME = $prevHome
  if (Test-Path -LiteralPath $work) {
    for ($i = 0; $i -lt 10; $i++) {
      Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
      if (-not (Test-Path -LiteralPath $work)) { break }
      Start-Sleep -Milliseconds 500
    }
  }
}
if ($failed) { exit 1 }
exit 0
