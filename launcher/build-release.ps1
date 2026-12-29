<#
Builds FClient-Launcher.exe for players and refuses to finish if the result isn't fit to publish.

    .\build-release.ps1 -PublicKey <64 hex characters> -MinimumRelease 1.0.0
    .\build-release.ps1 -Channel beta -PublicKey <64 hex characters> -MinimumRelease 1.0.0-rc.2

-PublicKey       public half of the key that signs FClient's jars (tools/sign-release.mjs)
-MinimumRelease  oldest FClient version this launcher may install
-Channel         stable (default) installs published releases. beta only installs the signed build that lies next to it,
                 into a profile of its own. Give each channel its own CARGO_TARGET_DIR, the file has the same name.
-Test            allows a build without a key. It can't install FClient from the internet, so never publish it.
#>
param([string]$PublicKey, [string]$MinimumRelease, [ValidateSet('stable', 'beta')][string]$Channel = 'stable', [switch]$Test)
$ErrorActionPreference = 'Stop'
$Channel = $Channel.ToLowerInvariant()
if ($Test -and ($PublicKey -or $MinimumRelease)) { throw 'A -Test build cannot use a release key or version floor.' }
if (-not $Test -and $PublicKey -notmatch '^[0-9a-fA-F]{64}$') { throw 'Give the public key with -PublicKey (64 hex characters).' }
# A program can be renamed but not re-checked by eye, so the version has to fit the channel.
$number = '(?:0|[1-9][0-9]*)'
$versions = '^' + $number + '\.' + $number + '\.' + $number + @{ stable = '\z'; beta = '-rc\.[1-9][0-9]*\z' }[$Channel]
if ($MinimumRelease -and $MinimumRelease -cnotmatch $versions) { throw "$MinimumRelease is not a $Channel version." }
$PublicKey = ([string]$PublicKey).ToLowerInvariant()
if (-not $Test -and -not $MinimumRelease) { throw 'Give the oldest allowed FClient version with -MinimumRelease.' }
if (-not $Test) {
    & python -I -B "$PSScriptRoot\release_source.py" check-inputs
    if ($LASTEXITCODE) { throw 'Launcher source or asset check failed.' }
}

$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$target = if ($env:CARGO_TARGET_DIR) { $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($env:CARGO_TARGET_DIR) } else { Join-Path $PSScriptRoot 'target' }
$sysroot = (& rustc --print sysroot).Trim()
# Rust writes source paths into the program for its error messages. Later rules win, so the general one comes first.
$flags = @('-C', 'target-feature=+crt-static',
    '--remap-path-prefix', "$($env:USERPROFILE)=home",
    '--remap-path-prefix', "$sysroot=rust",
    '--remap-path-prefix', "$cargo=cargo",
    '--remap-path-prefix', "$target=target",
    '--remap-path-prefix', "$PSScriptRoot=launcher",
    '-C', 'link-arg=/PDBALTPATH:%_PDB%')
$names = 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_TARGET_DIR', 'FCLIENT_RELEASE_PUBLIC_KEY', 'FCLIENT_MINIMUM_RELEASE', 'FCLIENT_CHANNEL'
$before = @{}; foreach ($n in $names) { $before[$n] = [Environment]::GetEnvironmentVariable($n) }
Push-Location $PSScriptRoot
try {
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
    $env:CARGO_TARGET_DIR = $target
    $env:FCLIENT_RELEASE_PUBLIC_KEY = if ($PublicKey) { $PublicKey } else { $null }
    $env:FCLIENT_MINIMUM_RELEASE = if ($MinimumRelease) { $MinimumRelease } else { $null }
    $env:FCLIENT_CHANNEL = $Channel
    & cargo build --release --locked
    if ($LASTEXITCODE) { throw 'The build failed.' }
} finally {
    Pop-Location
    foreach ($n in $names) { [Environment]::SetEnvironmentVariable($n, $before[$n]) }
}

$exe = Join-Path $target 'release\FClient-Launcher.exe'
$text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($exe))
$problems = @()
if ($text -match '(?i)VCRUNTIME\d+\.dll') { $problems += 'it needs the Visual C++ runtime' }
if ($text -match '(?i)[a-z]:[\\/]+users[\\/]') { $problems += 'it contains a path from this Windows account' }
if ($text.IndexOf($env:USERNAME + '\', [StringComparison]::OrdinalIgnoreCase) -ge 0) { $problems += 'it contains this Windows account name' }
if ($PublicKey -and $text.IndexOf($PublicKey, [StringComparison]::Ordinal) -lt 0) { $problems += 'the public key is missing' }
$product = @{ stable = 'FClient Launcher'; beta = 'FClient Beta Launcher' }[$Channel]
$info = (Get-Item $exe).VersionInfo
if ($info.ProductName -ne $product) { $problems += "it is $($info.ProductName) instead of $product" }
if (-not $Test -and $info.Comments -cne "FClient-pair-v1|$product|$MinimumRelease|$PublicKey|") {
    $problems += 'the embedded channel, version floor or public key does not match the requested release'
}
if ($problems) { throw "Don't publish this file: $($problems -join '; ')." }
if ($Test) { Write-Warning 'Test build without a release key. Do not publish it.' }
"File:    $exe"
"Channel: $Channel"
"Version: $($info.FileVersion)"
"Signed:  $((Get-AuthenticodeSignature $exe).Status)"
"SHA-256: $((Get-FileHash $exe -Algorithm SHA256).Hash.ToLowerInvariant())"
