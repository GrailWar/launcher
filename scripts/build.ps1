# Windows x64, standalone public launcher repository. No server checkout needed.
[CmdletBinding()]
param(
    [string]$PublicConfig = "$PSScriptRoot\..\configs\client.json",
    [switch]$Distribution,
    [switch]$TrustedBuild,
    [switch]$SkipNpm,
    [switch]$SkipTests
)
$ErrorActionPreference = 'Stop'
$Root = Split-Path $PSScriptRoot -Parent
$ConfigFile = (Resolve-Path -LiteralPath $PublicConfig).Path
$Public = Get-Content -Raw -Encoding utf8 -LiteralPath $ConfigFile | ConvertFrom-Json
$OldConfig = $env:GW_CLIENT_CONFIG
$OldTrust = $env:GW_REQUIRE_TRUST
$env:GW_CLIENT_CONFIG = $ConfigFile
$env:GW_REQUIRE_TRUST = if ($Distribution -or $TrustedBuild) {'1'} else {'0'}
function Assert-LauncherStep([string]$Step) {
    if ($LASTEXITCODE -ne 0) {throw "Failed at $Step, exit $LASTEXITCODE"}
}
Push-Location $Root
try {
    & node "$PSScriptRoot\check-public.mjs"
    Assert-LauncherStep 'Public source boundary'
    if ($Distribution) {
        if (!$Public.manifest_keys -or !$Public.updater_key) {throw 'Production needs public manifest and updater keys.'}
        if (!$env:TAURI_SIGNING_PRIVATE_KEY -and !$env:TAURI_SIGNING_PRIVATE_KEY_PATH) {
            throw 'Provide a Tauri signing key through a protected build environment.'
        }
    }
    if (!$SkipNpm) {
        & npm.cmd ci --no-audit --no-fund
        Assert-LauncherStep 'npm ci'
    }
    $Cli = "$Root\node_modules\@tauri-apps\cli\tauri.js"
    & node "$Root\node_modules\typescript\bin\tsc" --noEmit
    Assert-LauncherStep 'TypeScript'
    $VersionMatch = Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"(\d+\.\d+\.\d+)"$'
    if (@($VersionMatch).Count -ne 1) {throw 'Set the release version once in Cargo.toml.'}
    $Version = $VersionMatch.Matches[0].Groups[1].Value
    $Flavour = if ($Distribution) {'signed'} else {'local'}
    $Dest = "$Root\out\windows\$Flavour"
    New-Item -ItemType Directory -Force -Path $Dest | Out-Null
    $Options = @{version=$Version}
    if ($Distribution -or $TrustedBuild) {
        $Options = Get-Content -Raw -Encoding utf8 -LiteralPath "$Root\configs\launcher-updater.json" | ConvertFrom-Json
        $Options.bundle.createUpdaterArtifacts = [bool]$Distribution
        $Options | Add-Member -NotePropertyName version -NotePropertyValue $Version
        $Options.plugins.updater | Add-Member -NotePropertyName pubkey -NotePropertyValue $Public.updater_key
    }
    $Override = "$Dest\launcher-build.json"
    [IO.File]::WriteAllText($Override, ($Options | ConvertTo-Json -Depth 10), [Text.UTF8Encoding]::new($false))
    Push-Location "$Root\apps\launcher"
    try {
        & node $Cli build --ci --bundles nsis --config $Override -- --locked
        Assert-LauncherStep 'Launcher NSIS'
    } finally {Pop-Location}
    if (!$SkipTests) {
        & cargo test --locked --workspace
        Assert-LauncherStep 'Rust tests'
        & node "$Root\tests\launcher-dom.mjs"
        Assert-LauncherStep 'Launcher UI'
    }
    $Source = "$Root\target\release\bundle\nsis\GrailWar Launcher_$($Version)_x64-setup.exe"
    $Target = "$Dest\GrailWar-Launcher-$Version-x64-setup.exe"
    Copy-Item -LiteralPath $Source -Destination $Target -Force
    Copy-Item -LiteralPath "$Root\target\release\grailwar-launcher.exe" -Destination $Dest -Force
    if ($Distribution) {Copy-Item -LiteralPath "$Source.sig" -Destination "$Target.sig" -Force}
    Get-FileHash -LiteralPath $Target -Algorithm SHA256
    Write-Output "Launcher artifacts saved in $Dest"
} finally {
    $env:GW_CLIENT_CONFIG=$OldConfig
    $env:GW_REQUIRE_TRUST=$OldTrust
    Pop-Location
}