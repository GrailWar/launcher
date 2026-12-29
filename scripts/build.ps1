# Windows x64, standalone public launcher repository. No server checkout needed.
[CmdletBinding()]
param(
    [string]$PublicConfig = "$PSScriptRoot\..\configs\client.json",
    [switch]$Distribution,
    [switch]$SkipNpm,
    [switch]$SkipTests
)
$ErrorActionPreference = 'Stop'
$Root = Split-Path $PSScriptRoot -Parent
$ConfigFile = (Resolve-Path -LiteralPath $PublicConfig).Path
$OldConfig = $env:GW_CLIENT_CONFIG
$OldTrust = $env:GW_REQUIRE_TRUST
$env:GW_CLIENT_CONFIG = $ConfigFile
$env:GW_REQUIRE_TRUST = if ($Distribution) {'1'} else {'0'}
function Assert-LauncherStep([string]$Step) {
    if ($LASTEXITCODE -ne 0) {throw "Failed at $Step, exit $LASTEXITCODE"}
}
Push-Location $Root
try {
    & node "$PSScriptRoot\check-public.mjs" $ConfigFile
    Assert-LauncherStep 'Public source boundary'
    if ($Distribution) {
        try {
            $Public = Get-Content -Raw -Encoding utf8 -LiteralPath $ConfigFile | ConvertFrom-Json
        } catch { throw 'Invalid public build configuration.' }
        if (!$Public.manifest_keys -or !$Public.package_keys -or !$Public.updater_key) {throw 'Production needs public manifest, package and updater keys.'}
    }
    if (!$SkipNpm) {
        & npm.cmd ci --no-audit --no-fund
        Assert-LauncherStep 'npm ci'
    }
    if (!$SkipTests) {
        & node "$Root\tests\public-source.mjs"
        Assert-LauncherStep 'Public source regression tests'
    }
    $Cli = "$Root\node_modules\@tauri-apps\cli\tauri.js"
    & node "$Root\node_modules\typescript\bin\tsc" --noEmit
    Assert-LauncherStep 'TypeScript'
    $VersionMatch = Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"(\d+\.\d+\.\d+)"$'
    if (@($VersionMatch).Count -ne 1) {throw 'Set the release version once in Cargo.toml.'}
    $Version = $VersionMatch.Matches[0].Groups[1].Value
    $Flavour = if ($Distribution) {'release'} else {'local'}
    $Dest = "$Root\out\windows\$Flavour"
    New-Item -ItemType Directory -Force -Path $Dest | Out-Null
    $Options = @{version=$Version}
    if ($Distribution) {
        try {
            $Options = Get-Content -Raw -Encoding utf8 -LiteralPath "$Root\configs\launcher-updater.json" | ConvertFrom-Json
        } catch { throw 'Invalid public updater configuration.' }
        $Options | Add-Member -NotePropertyName version -NotePropertyValue $Version
        $Options.plugins.updater | Add-Member -NotePropertyName pubkey -NotePropertyValue $Public.updater_key
    }
    $Temp = [IO.Directory]::CreateTempSubdirectory('grailwar-launcher-')
    try {
        $Override = Join-Path $Temp.FullName 'launcher-build.json'
        [IO.File]::WriteAllText($Override, ($Options | ConvertTo-Json -Depth 10), [Text.UTF8Encoding]::new($false))
        & node $Cli build --ci --bundles nsis --config $Override -- --locked
        Assert-LauncherStep 'Launcher NSIS'
    } finally { $Temp.Delete($true) }
    if (!$SkipTests) {
        & cargo test --locked --workspace --all-targets
        Assert-LauncherStep 'Rust tests'
        & cargo test --locked -p gw-platform install::tests::prepared_menu_recheck -- --include-ignored --exact --color never |
            Tee-Object -Variable recheck
        Assert-LauncherStep 'Prepared menu and recovery'
        if (!($recheck -clike 'test result: ok. 1 passed; 0 failed; 0 ignored;*')) {
            throw 'Prepared menu and recovery test did not run.'
        }
        & node "$Root\tests\launcher-dom.mjs"
        Assert-LauncherStep 'Launcher UI'
    }
    $CargoTarget = if ($env:CARGO_TARGET_DIR) {(Resolve-Path -LiteralPath $env:CARGO_TARGET_DIR).Path} else {"$Root\target"}
    $Source = "$CargoTarget\release\bundle\nsis\GrailWar Launcher_$($Version)_x64-setup.exe"
    $Target = "$Dest\GrailWar-Launcher-$Version-x64-setup.exe"
    [IO.File]::Move($Source, $Target, $true)
    # Production signatures are created in a separate protected CI step.
    if ($Distribution -and (Test-Path -LiteralPath "$Target.sig")) {Remove-Item -LiteralPath "$Target.sig"}
    Get-FileHash -LiteralPath $Target -Algorithm SHA256
    Write-Output "Launcher artifacts saved in $Dest"
} finally {
    $env:GW_CLIENT_CONFIG=$OldConfig
    $env:GW_REQUIRE_TRUST=$OldTrust
    Pop-Location
}
