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
foreach ($App in @('Launcher')) {
    $Product = "GrailWar $App"
    $Key = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$Product"
    $Data = if ($App -eq 'Launcher') {'Client'} else {'Publisher'}
    $DataRoot = Join-Path $env:LOCALAPPDATA "GrailWar\$Data"
    if ((Test-Path -LiteralPath $Key) -or (Test-Path -LiteralPath $DataRoot)) {throw 'Existing install, aborting fixture.'}
    $Exe = @(Get-ChildItem -LiteralPath $Source -File -Filter "GrailWar-$App-*-x64-setup.exe")
    if ($Exe.Count -ne 1) {throw 'Expected one NSIS setup per product.'}
    $Dir=Join-Path $Root $App
    $Bin=Join-Path $Dir ('grailwar-'+$App.ToLowerInvariant()+'.exe')
    $Uninstall=Join-Path $Dir 'uninstall.exe'
    $Keep = if ($App -eq 'Launcher') {'settings.json'} else {'queue.json'}
    $Marker=Join-Path $DataRoot $Keep
    foreach ($Phase in @('update','keep','purge')) {
        Start-GrailWarSmokeProcess $Exe[0].FullName "/S /D=$Dir"
        foreach ($Path in @($Key,$Bin,$Uninstall)) {
            if (!(Test-Path -LiteralPath $Path)) {throw "Missing $Path"}
        }
        New-Item -ItemType Directory -Path $DataRoot -Force | Out-Null
        [IO.File]::WriteAllText($Marker,'[]')
        $Flags = switch ($Phase) {'update' {'/UPDATE'} 'keep' {''} 'purge' {'/DELETEAPPDATA'}}
        # The documented _?= parameter keeps the parent process attached until cleanup ends.
        Start-GrailWarSmokeProcess $Uninstall "/S $Flags _?=$Dir"
        if ((Test-Path -LiteralPath $Bin) -or (Test-Path -LiteralPath $Key)) {throw 'Uninstall incomplete'}
        if ((Test-Path -LiteralPath $Marker) -ne ($Phase -ne 'purge')) {throw "Wrong data retention for $Phase"}
    }
    Write-Output "Install, update, uninstall and purge passed for $Product"
}