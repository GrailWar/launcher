# Silent, disposable Windows runner only. No desktop or existing client installation is used.
[CmdletBinding()]
param([string]$Source = "$PSScriptRoot\..\out\windows\local")
$ErrorActionPreference='Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows') {
    throw 'Only use on a disposable GitHub-hosted Windows worker.'
}
$TempRoot = (Resolve-Path -LiteralPath $env:RUNNER_TEMP).Path
$Root = Join-Path $TempRoot ('gw-smoke-'+[guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $Root | Out-Null
function Start-GrailWarSmokeProcess([string]$Path,[string]$Options) {
    $Task = Start-Process -FilePath $Path -ArgumentList $Options -WindowStyle Hidden -PassThru
    if (!$Task.WaitForExit(180000)) {throw 'Windows installer timeout'}
    if ($Task.ExitCode -ne 0) {throw "NSIS failed, exit $($Task.ExitCode)"}
}
$Key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\GrailWar Launcher'
$DataRoot = Join-Path $env:LOCALAPPDATA 'GrailWar\Client'
if ((Test-Path -LiteralPath $Key) -or (Test-Path -LiteralPath $DataRoot)) {throw 'Existing install, aborting fixture.'}
$Exe = @(Get-ChildItem -LiteralPath $Source -File -Filter 'GrailWar-Launcher-*-x64-setup.exe')
if ($Exe.Count -ne 1) {throw 'Expected one Launcher NSIS setup.'}
$Dir = Join-Path $Root 'Launcher'
$Bin = Join-Path $Dir 'grailwar-launcher.exe'
$Uninstall = Join-Path $Dir 'uninstall.exe'
$Markers = @(
    'settings.json'
    'projects\amber\settings.json'
    'projects\amber\join-times.json'
    ('objects\' + ('a' * 64) + '.gwp.partial')
    ('artwork\' + ('b' * 64) + '.webp')
)
$Personal = Join-Path $DataRoot 'projects\other\installations\default\user\saves\world\level.dat'
foreach ($Phase in @('update','keep','purge')) {
    Start-GrailWarSmokeProcess $Exe[0].FullName "/S /D=$Dir"
    foreach ($Path in @($Key,$Bin,$Uninstall)) {
        if (!(Test-Path -LiteralPath $Path)) {throw "Missing $Path"}
    }
    foreach ($Relative in $Markers) {
        $Marker = Join-Path $DataRoot $Relative
        [IO.Directory]::CreateDirectory((Split-Path -Parent $Marker)) | Out-Null
        [IO.File]::WriteAllText($Marker,'{"auto_update":false}')
    }
    if ($Phase -eq 'update') {
        [IO.Directory]::CreateDirectory((Split-Path -Parent $Personal)) | Out-Null
        [IO.File]::WriteAllText($Personal,'player-owned')
    }
    $Flags = switch ($Phase) {'update' {'/UPDATE'} 'keep' {''} 'purge' {'/DELETEAPPDATA'}}
    # The documented _?= parameter keeps the parent process attached until cleanup ends.
    Start-GrailWarSmokeProcess $Uninstall "/S $Flags _?=$Dir"
    if ((Test-Path -LiteralPath $Bin) -or (Test-Path -LiteralPath $Key)) {throw 'Uninstall incomplete'}
    foreach ($Relative in $Markers) {
        $Marker = Join-Path $DataRoot $Relative
        if ((Test-Path -LiteralPath $Marker) -ne ($Phase -ne 'purge')) {throw "Wrong data retention for $Phase ($Relative)"}
        if ($Phase -ne 'purge' -and [IO.File]::ReadAllText($Marker) -cne '{"auto_update":false}') {throw "Changed data for $Phase ($Relative)"}
    }
    if ([IO.File]::ReadAllText($Personal) -cne 'player-owned') {throw "User save changed during $Phase"}
}
Write-Output 'Install, update-mode removal, uninstall and purge passed for GrailWar Launcher'
