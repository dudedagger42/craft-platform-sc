<#
.SYNOPSIS
  Builds and packages the Windows (x64) Craft demo: craft-platform-demo-5.zip (SolidCraft with the add-in host,
  the FieldCraft add-in, the demo add-ins, designs, launcher, README, licence files) and its .sha256 file.

.DESCRIPTION
  Run it from the repository root in Windows PowerShell 5.1 or PowerShell 7, with Rust (rustup; rust-toolchain.toml
  installs 1.99.1) and the MSVC build tools installed:

      powershell -ExecutionPolicy Bypass -File tools\package-craft-win.ps1 -Build

  -Build builds everything first (a long first build: several GB of disk, 30+ minutes). Without it the script packages
  binaries you built yourself; the commands it would run are the three in Build-All below.

  The build remaps the workspace, the cargo registry / git checkouts, the rustup toolchain and the target folder
  (--remap-path-prefix), so no user name or folder of the build machine ends up in the programs; the script then
  scans every file of the package for those strings and fails if it finds one.

  This is how the demo's FieldCraft add-in folder is made, too: addin.json (addins\fieldcraft\apps\fieldcraft-addin\addin.json,
  which names the Windows program bin\fieldcraft-addin.exe), icon.png (addins\fieldcraft\assets\app-icon\icon.png),
  bin\fieldcraft-addin.exe, and the `files` list written into addin.json by `cargo xtask add-files` (run in craft-vendor).
  Pass the folder to `package` / `add-files` as the add-in folder; put it in a folder under your profile.

.PARAMETER Out
  Where the staging folder and the zip go (default: dist\craft-win under the repository).
.PARAMETER TargetDir
  Cargo target folder for the build (default: a folder under -Out).
.PARAMETER Build
  Build SolidCraft, FieldCraft and the demo add-ins before packaging.
#>
[CmdletBinding()]
param(
  [string]$Out = "",
  [string]$TargetDir = "",
  [switch]$Build
)
$ErrorActionPreference = "Stop"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
if (-not $Out) { $Out = Join-Path $Root "dist\craft-win" }
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
if (-not $TargetDir) { $TargetDir = Join-Path $Out "target" }
New-Item -ItemType Directory -Force $TargetDir | Out-Null
$TargetDir = (Resolve-Path $TargetDir).Path
$Name = "craft-platform-demo-5"
$Stage = Join-Path $Out "craft-platform-demo"
$Zip = Join-Path $Out "$Name.zip"

function Get-RemapFlags {
  $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE ".cargo" }
  $rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE ".rustup" }
  @(
    "--remap-path-prefix=$Root=/src",
    "--remap-path-prefix=$cargoHome=/cargo",
    "--remap-path-prefix=$rustupHome=/rustup",
    "--remap-path-prefix=$TargetDir=/target",
    "--remap-path-prefix=$env:USERPROFILE=/home"
  ) -join " "
}

function Build-All {
  $env:CARGO_TARGET_DIR = $TargetDir
  $env:RUSTFLAGS = Get-RemapFlags
  Push-Location $Root
  try {
    # 1. SolidCraft with the add-in host (the "profiling" profile: optimised, no link-time optimisation).
    cargo build --profile profiling --locked -p solidcraft --features addins
    if ($LASTEXITCODE) { throw "solidcraft build failed" }
    # 2. The FieldCraft add-in (its own workspace).
    Push-Location (Join-Path $Root "addins\fieldcraft")
    try { cargo build --release --locked -p fieldcraft-addin } finally { Pop-Location }
    if ($LASTEXITCODE) { throw "fieldcraft build failed" }
    # 3. The sample add-ins of the demo (the testkit's programs; they share the platform crates' own workspace).
    Push-Location (Join-Path $Root "craft-vendor")
    try { cargo build --release --locked -p craft-addin-testkit --bins } finally { Pop-Location }
    if ($LASTEXITCODE) { throw "demo add-ins build failed" }
  } finally { Pop-Location; Remove-Item Env:\RUSTFLAGS -ErrorAction SilentlyContinue }
}

if ($Build) { Build-All }

# The programs, where the builds above put them.
$ScExe = Join-Path $TargetDir "profiling\solidcraft.exe"
$FcExe = Join-Path $TargetDir "release\fieldcraft-addin.exe"
$EchoExe = Join-Path $TargetDir "release\craft-echo-addin.exe"
$CamExe = Join-Path $TargetDir "release\craft-cam-demo.exe"
foreach ($f in $ScExe, $FcExe, $EchoExe, $CamExe) { if (-not (Test-Path $f)) { throw "missing $f (run with -Build, or build it first)" } }

if (Test-Path $Stage) { Remove-Item -Recurse -Force $Stage }
if (Test-Path $Zip) { Remove-Item -Force $Zip }
$demo = Join-Path $Root "addins\demo"
foreach ($d in "solidcraft", "addins", "designs") { New-Item -ItemType Directory -Force (Join-Path $Stage $d) | Out-Null }

# SolidCraft and its licence files.
Copy-Item $ScExe (Join-Path $Stage "solidcraft\solidcraft.exe")
foreach ($f in "LICENSE-APACHE", "LICENSE-MIT", "LICENSE-BRAND", "NOTICE", "THIRD-PARTY-LICENSES.txt") { Copy-Item (Join-Path $Root $f) (Join-Path $Stage "solidcraft\$f") }

# Add-in folders: manifest, program, `files` list.
function New-AddinFolder($id, $manifest, $programs, $icon) {
  $dir = Join-Path $Stage "addins\$id"
  New-Item -ItemType Directory -Force $dir | Out-Null
  Copy-Item $manifest (Join-Path $dir "addin.json")
  if ($icon) { Copy-Item $icon (Join-Path $dir "icon.png") }
  if ($programs.Count) {
    New-Item -ItemType Directory -Force (Join-Path $dir "bin") | Out-Null
    foreach ($p in $programs) { Copy-Item $p (Join-Path $dir ("bin\" + (Split-Path $p -Leaf))) }
    Push-Location (Join-Path $Root "craft-vendor")
    try { cargo xtask add-files $dir; if ($LASTEXITCODE) { throw "add-files failed for $id" } } finally { Pop-Location }
  }
}
$fc = Join-Path $Root "addins\fieldcraft"
New-AddinFolder "fieldcraft" (Join-Path $fc "apps\fieldcraft-addin\addin.json") @($FcExe) (Join-Path $fc "assets\app-icon\icon.png")
New-AddinFolder "echo" (Join-Path $demo "windows\addins\echo\addin.json") @($EchoExe) $null
New-AddinFolder "cam-demo" (Join-Path $demo "windows\addins\cam-demo\addin.json") @($CamExe) $null
New-AddinFolder "demo-needs-mesh" (Join-Path $demo "windows\addins\demo-needs-mesh\addin.json") @($EchoExe) $null
New-AddinFolder "demo-platform-block" (Join-Path $demo "windows\addins\demo-platform-block\addin.json") @() $null

# Designs, launcher, README.
Copy-Item (Join-Path $demo "designs\*.solidcraft") (Join-Path $Stage "designs")
# Both are text for Notepad and cmd.exe: write them with CRLF line ends whatever the checkout has.
foreach ($f in "README.txt", "Start SolidCraft demo.cmd") {
  $text = [System.IO.File]::ReadAllText((Join-Path $demo "windows\$f")) -replace "`r?`n", "`r`n"
  [System.IO.File]::WriteAllText((Join-Path $Stage $f), $text, (New-Object System.Text.UTF8Encoding($false)))
}

# FieldCraft's licence files and the licences of the crates the add-in is built from (cargo tree: normal and build
# dependencies for Windows x64).
Copy-Item (Join-Path $fc "LICENSE-APACHE") (Join-Path $Stage "FieldCraft-LICENSE-APACHE")
Copy-Item (Join-Path $fc "LICENSE-MIT") (Join-Path $Stage "FieldCraft-LICENSE-MIT")
Copy-Item (Join-Path $fc "NOTICE") (Join-Path $Stage "FieldCraft-NOTICE")
Push-Location $fc
try {
  $tree = cargo tree --locked -p fieldcraft-addin --target x86_64-pc-windows-msvc -e normal,build --prefix none --format "{p}|{l}"
  if ($LASTEXITCODE) { throw "cargo tree failed" }
} finally { Pop-Location }
$rows = $tree | ForEach-Object {
  $line = $_ -replace ' \(\*\)$', ''
  if ($line -match '^(\S+) v(\S+?)(?: \([^)]*\))*\|(.*)$') { "{0} {1}  ({2})" -f $Matches[1], $Matches[2], $Matches[3] }
} | Sort-Object -Unique
$head = @(
  "Third-party crates the FieldCraft add-in (addins\fieldcraft\bin\fieldcraft-addin.exe) is built from, with the licence",
  "each declares (cargo tree, normal and build dependencies, x86_64-pc-windows-msvc). The licence texts are in each crate's",
  "source. SolidCraft's own list is solidcraft\THIRD-PARTY-LICENSES.txt.",
  ""
)
Set-Content -Path (Join-Path $Stage "THIRD-PARTY-LICENSES-FieldCraft.txt") -Value ($head + $rows) -Encoding Ascii

# Leak scan: no user name or build folder in any file of the package (ASCII and UTF-16LE).
Add-Type -TypeDefinition @"
public static class Craft {
  public static int Count(byte[] d, byte[] p) {
    int n = 0;
    for (int i = 0; i <= d.Length - p.Length; i++) {
      if (d[i] != p[0]) continue;
      int j = 1; while (j < p.Length && d[i + j] == p[j]) j++;
      if (j == p.Length) { n++; i += p.Length - 1; }
    }
    return n;
  }
}
"@
$needles = @($Root, $Root.Replace("\", "/"), $TargetDir, $TargetDir.Replace("\", "/"), $env:USERPROFILE, $env:USERPROFILE.Replace("\", "/"))
if ($env:USERNAME.Length -ge 4) { $needles += $env:USERNAME }
$needles = $needles | Where-Object { $_ } | Sort-Object -Unique
$hits = 0
Get-ChildItem -Recurse -File $Stage | ForEach-Object {
  $bytes = [System.IO.File]::ReadAllBytes($_.FullName)
  foreach ($n in $needles) {
    foreach ($enc in [System.Text.Encoding]::ASCII, [System.Text.Encoding]::Unicode) {
      $c = [Craft]::Count($bytes, $enc.GetBytes($n))
      if ($c) { $hits += $c; Write-Warning "$($_.FullName): $c x '$n' ($($enc.EncodingName))" }
    }
  }
}
if ($hits) { throw "$hits leak(s) found: not zipping" }

# Zip (forward-slash entry names) and the checksum.
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::CreateFromDirectory($Stage, $Zip, [System.IO.Compression.CompressionLevel]::Optimal, $true)
$sha = (Get-FileHash $Zip -Algorithm SHA256).Hash.ToLower()
Set-Content -Path "$Zip.sha256" -Value "$sha  $Name.zip" -Encoding Ascii
"$sha  $Zip"
