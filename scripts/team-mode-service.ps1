param(
  [Parameter(Position=0)]
  [ValidateSet('start','stop','restart','status','doctor','repair','install-startup','uninstall-startup')]
  [string]$Action = 'status',
  [string]$HostName = '127.0.0.1',
  [int]$Port = 8786
)

$ErrorActionPreference = 'Stop'

$RepoRoot = Resolve-Path "$PSScriptRoot\.."
$DataDir = Join-Path $RepoRoot ".agent-teams"
$TeamModeHome = if ($env:TEAM_MODE_HOME) { $env:TEAM_MODE_HOME } else { Join-Path $HOME ".team-mode" }
$RuntimeDir = Join-Path $TeamModeHome "runtime"
$RuntimeInfo = Join-Path $RuntimeDir "http-mcp.json"
$ServiceProcessName = "team_mode_service"

function ServiceExe {
  if ($env:TEAM_MODE_SERVICE_EXE -and (Test-Path $env:TEAM_MODE_SERVICE_EXE)) {
    return (Resolve-Path $env:TEAM_MODE_SERVICE_EXE).Path
  }
  $ReleaseExe = Join-Path $RepoRoot "target\release\team_mode_service.exe"
  if (Test-Path $ReleaseExe) { return $ReleaseExe }
  $DebugExe = Join-Path $RepoRoot "target\debug\team_mode_service.exe"
  if (Test-Path $DebugExe) { return $DebugExe }
  throw "team_mode_service.exe not found; build it first"
}

function RuntimeJson {
  if (-not (Test-Path $RuntimeInfo)) { return $null }
  return Get-Content $RuntimeInfo -Raw | ConvertFrom-Json
}

function AssertConfiguredPort($Info) {
  if (-not $Info) { return }
  $actual = if ($Info.port) { [int]$Info.port } else { 8786 }
  if ($actual -ne $Port) {
    throw "registered Team Mode service uses port $actual but configured port is $Port; automatic port adoption is disabled. Run: team_mode_service doctor --repair"
  }
}

function Test-IsTeamModeServiceProcessName($ProcessName) {
  if (-not $ProcessName) { return $false }
  return $ProcessName -eq $ServiceProcessName
}

function ServiceProcess($PidValue) {
  if (-not $PidValue) { return $false }
  $process = Get-Process -Id $PidValue -ErrorAction SilentlyContinue
  if (-not $process) { return $null }
  if (-not (Test-IsTeamModeServiceProcessName $process.ProcessName)) {
    return $null
  }
  return $process
}

function TestServiceHttp($Info) {
  if (-not $Info) { return $false }
  try {
    $tokenPath = if ($Info.token_file) { $Info.token_file } else { $Info.tokenFile }
    $token = Get-Content $tokenPath -Raw
    $body = @{ jsonrpc='2.0'; id=1; method='initialize'; params=@{} } | ConvertTo-Json -Compress
    $headers = @{ Authorization = "Bearer $($token.Trim())" }
    Invoke-RestMethod -Method Post -Uri $Info.url -Headers $headers -Body $body -ContentType 'application/json' | Out-Null
    return $true
  } catch {
    return $false
  }
}

function StartService {
  New-Item -ItemType Directory -Force -Path $RuntimeDir | Out-Null
  $info = RuntimeJson
  if ($info -and $info.pid) {
    AssertConfiguredPort $info
    $process = ServiceProcess $info.pid
    if ($process -and (TestServiceHttp $info)) {
      $web = $info.url -replace '/mcp$',''
      Write-Host "running pid=$($info.pid) mcp=$($info.url) web=$web"
      return
    }
    Write-Host "stale runtime pid=$($info.pid); starting service"
  }
  $exe = ServiceExe
  $log = Join-Path $RuntimeDir "service.stderr.log"
  $args = @(
    '--data-dir', $DataDir,
    '--project-root', $RepoRoot,
    '--host', $HostName,
    '--port', "$Port"
  )
  Start-Process -FilePath $exe -ArgumentList $args -WorkingDirectory $RepoRoot -WindowStyle Hidden -RedirectStandardError $log
  for ($attempt = 0; $attempt -lt 40; $attempt++) {
    Start-Sleep -Milliseconds 250
    $started = RuntimeJson
    if ($started -and (ServiceProcess $started.pid) -and (TestServiceHttp $started)) {
      $web = $started.url -replace '/mcp$',''
      Write-Host "running pid=$($started.pid) mcp=$($started.url) web=$web"
      return
    }
  }
  throw "team_mode_service did not become ready within 10 seconds; inspect $log"
}

function StopService {
  $info = RuntimeJson
  if ($info -and (ServiceProcess $info.pid)) {
    if (-not (TestServiceHttp $info)) {
      Write-Host "refusing to stop pid=$($info.pid): authenticated service probe failed"
      exit 1
    }
    Stop-Process -Id $info.pid -Force
    Write-Host "stopped pid=$($info.pid)"
  } else {
    Write-Host "not running"
  }
}

function StatusService {
  $info = RuntimeJson
  if (-not $info) {
    Write-Host "not running: missing $RuntimeInfo"
    exit 1
  }
  AssertConfiguredPort $info
  if (-not (ServiceProcess $info.pid)) {
    Write-Host "not running: stale pid=$($info.pid)"
    exit 1
  }
  if (-not (TestServiceHttp $info)) {
    Write-Host "not running: service pid=$($info.pid) failed authenticated probe"
    exit 1
  }
  $web = $info.url -replace '/mcp$',''
  Write-Host "running pid=$($info.pid) mcp=$($info.url) web=$web"
}

if ($MyInvocation.InvocationName -ne '.') {
  switch ($Action) {
    'start' { StartService }
    'stop' { StopService }
    'restart' { StopService; StartService }
    'status' { StatusService }
    'doctor' { & (ServiceExe) '--project-root' $RepoRoot '--port' "$Port" 'doctor' }
    'repair' { & (ServiceExe) '--project-root' $RepoRoot '--port' "$Port" 'doctor' '--repair' }
    'install-startup' { Write-Host "startup install is not implemented yet; use start from your shell profile if needed" }
    'uninstall-startup' { Write-Host "startup uninstall is not implemented yet" }
  }
}
