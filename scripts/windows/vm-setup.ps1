<#
Windows VM half of Memlore's Windows toolchain (plan docs/plans/2026-12-03-windows-desktop,
Task 1.4). `bash scripts/windows/vm.sh setup` copies this script into the Windows VM and runs
it there; it is never run on the Mac. Windows PowerShell 5.1, ASCII only.

Idempotent, and everything it installs or builds lives under C:\Build\Memlore\:
  - Strawberry Perl and NASM (only for the OpenSSL build): the official portable zips,
    SHA-256 pinned, in tools\. Not on the machine PATH.
  - Node (the npm codex CLI of Phase 4, the 10.4 feed server): the official win-arm64 zip
    of the pinned version, SHA-256 pinned, in tools\, and its folder added to the user's
    PATH. Only that install counts (its node.exe must report $NodeVersion); any other
    node.exe on the PATH or in Program Files is ignored.
  - Checks that the Visual Studio 2022 Build Tools have the ARM64 tools and the
    ARM64-hosted x64 cross tools (vcvarsall arm64 and arm64_x64), and prints perl, nasm,
    node and both cl.exe banners.
No step needs administrator rights, and no winget: official zips keep everything under
C:\Build\Memlore (nodejs.org ships no win-arm64 MSI for the current LTS).

With -OpenSsl it also builds the pinned OpenSSL as static libs (no-shared no-tests, the
configure flags of the openssl-src crate that Cargo.lock vendors) for VC-WIN64-ARM and
VC-WIN64A into openssl\<triple>\ (include\, lib\libcrypto.lib, lib\libssl.lib, VERSION).
The tarball comes from github.com/openssl/openssl/releases and is refused unless its
SHA-256 equals $OpenSslSha256. A triple whose VERSION already equals the pin is not rebuilt.
OpenSSL compiles its static libs /MT /Zl: /Zl leaves the CRT out of the objects, so they
link into Rust's default /MD binaries, as the vendored openssl-src build does.

Exit status 0 on success, 1 on any failure.
#>
param(
  [switch]$OpenSsl
)

# The OpenSSL pin. scripts/windows/vm.sh parses these two lines (keep this exact form) and
# refuses to build when the version differs from Cargo.lock's openssl-src
# (300.5.4+3.5.4 -> 3.5.4). The SHA-256 is the one openssl.org publishes in
# openssl-<version>.tar.gz.sha256.
$OpenSslVersion = '3.5.4'
$OpenSslSha256 = '967311f84955316969bdb1d8d4b983718ef42338639c621ec4c34fddef355e99'

$PerlVersion = '5.42.3.1'
$PerlUrl = 'https://github.com/StrawberryPerl/Perl-Dist-Strawberry/releases/download/SP_54231_64bit/strawberry-perl-5.42.3.1-64bit-portable.zip'
$PerlSha256 = '6a081a811781c30aca51dbc036afd93092af91e3297901f02c17043795a10690'
$NasmVersion = '2.16.03'
$NasmUrl = 'https://www.nasm.us/pub/nasm/releasebuilds/2.16.03/win64/nasm-2.16.03-win64.zip'
$NasmSha256 = '3ee4782247bcb874378d02f7eab4e294a84d3d15f3f6ee2de2f47a46aa7226e6'
$NodeVersion = 'v26.14.0'
$NodeUrl = 'https://nodejs.org/dist/v26.14.0/node-v26.14.0-win-arm64.zip'
$NodeSha256 = '0ac064b041fe012ca8f95ee97f021f1d9538bb01b891d069a26a1874d1a17c20'

# Cmdlet errors stop the script; native tools run through Run, which does not (Windows
# PowerShell turns a native tool's stderr into errors when its own stderr is a pipe).
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Root = 'C:\Build\Memlore'
$Tools = Join-Path $Root 'tools'
$Downloads = Join-Path $Root 'downloads'
$Tmp = Join-Path $Root 'tmp'
$OpenSslOut = Join-Path $Root 'openssl'
$OpenSslBuild = Join-Path $Root 'openssl-build'

$Targets = @(
  @{ Triple = 'aarch64-pc-windows-msvc'; Config = 'VC-WIN64-ARM'; VcArg = 'arm64'; Cl = 'ARM64' },
  @{ Triple = 'x86_64-pc-windows-msvc'; Config = 'VC-WIN64A'; VcArg = 'arm64_x64'; Cl = 'x64' }
)

function Say([string]$m) { [Console]::Out.WriteLine($m); [Console]::Out.Flush() }

function Fail([string]$m) { throw $m }

# Runs a native tool; callers check $LASTEXITCODE.
function Run([string]$Exe, [string[]]$Arguments) {
  $ErrorActionPreference = 'Continue'
  & $Exe @Arguments
}

# Downloads $Url to $Path with curl.exe (part of Windows 11) and refuses it unless its
# SHA-256 equals $Sha256. A file already there with the right hash is kept.
function Get-Verified([string]$Url, [string]$Path, [string]$Sha256) {
  if ((Test-Path -LiteralPath $Path) -and ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -eq $Sha256)) {
    return
  }
  $part = "$Path.part"
  Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
  Say "==> downloading $Url"
  Run 'curl.exe' @('-fsSL', '--retry', '3', '-o', $part, $Url)
  if ($LASTEXITCODE -ne 0) { Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue; Fail "download failed: $Url" }
  $got = (Get-FileHash -LiteralPath $part -Algorithm SHA256).Hash
  if ($got -ne $Sha256) {
    Remove-Item -LiteralPath $part -Force
    Fail "refusing $Url : SHA-256 is $got, the pin is $Sha256"
  }
  Move-Item -LiteralPath $part -Destination $Path -Force
}

# Unpacks a zip into a fresh $Dest (tar.exe is bsdtar: much faster than Expand-Archive).
function Expand-Zip([string]$Zip, [string]$Dest) {
  Remove-Item -LiteralPath $Dest -Recurse -Force -ErrorAction SilentlyContinue
  New-Item -ItemType Directory -Force -Path $Dest | Out-Null
  Run 'tar.exe' @('-xf', $Zip, '-C', $Dest)
  if ($LASTEXITCODE -ne 0) { Fail "could not unpack $Zip" }
}

function Install-Perl {
  $dir = Join-Path $Tools "strawberry-$PerlVersion"
  $perl = Join-Path $dir 'perl\bin\perl.exe'
  if (Test-Path -LiteralPath $perl) { return $perl }
  Say "==> installing Strawberry Perl $PerlVersion (portable) in $dir"
  $zip = Join-Path $Downloads 'strawberry-perl-portable.zip'
  Get-Verified $PerlUrl $zip $PerlSha256
  Expand-Zip $zip $dir
  Remove-Item -LiteralPath $zip -Force
  if (-not (Test-Path -LiteralPath $perl)) { Fail "no perl.exe at $perl after unpacking" }
  return $perl
}

function Install-Nasm {
  $nasm = Join-Path $Tools "nasm-$NasmVersion\nasm.exe"
  if (Test-Path -LiteralPath $nasm) { return $nasm }
  Say "==> installing NASM $NasmVersion in $Tools"
  $zip = Join-Path $Downloads 'nasm-win64.zip'
  Get-Verified $NasmUrl $zip $NasmSha256
  # The zip holds one folder, nasm-<version>\.
  Remove-Item -LiteralPath (Join-Path $Tools "nasm-$NasmVersion") -Recurse -Force -ErrorAction SilentlyContinue
  Run 'tar.exe' @('-xf', $zip, '-C', $Tools)
  if ($LASTEXITCODE -ne 0) { Fail "could not unpack $zip" }
  Remove-Item -LiteralPath $zip -Force
  if (-not (Test-Path -LiteralPath $nasm)) { Fail "no nasm.exe at $nasm after unpacking" }
  return $nasm
}

# The pinned Node this script unpacks into $Tools, only when it reports $NodeVersion.
function Find-Node {
  $node = Join-Path $Tools "node-$NodeVersion-win-arm64\node.exe"
  if (-not (Test-Path -LiteralPath $node)) { return $null }
  $ver = @(Run $node @('--version')) | Select-Object -First 1
  if ($LASTEXITCODE -ne 0 -or "$ver".Trim() -ne $NodeVersion) { return $null }
  return $node
}

# Adds $Dir to the user's PATH (HKCU, no elevation) and to this process's PATH.
function Add-UserPath([string]$Dir) {
  $user = [Environment]::GetEnvironmentVariable('Path', 'User')
  $parts = @()
  if ($user) { $parts = @($user -split ';' | Where-Object { $_ }) }
  if ($parts -notcontains $Dir) {
    [Environment]::SetEnvironmentVariable('Path', (($parts + $Dir) -join ';'), 'User')
    Say "==> added $Dir to the user's PATH"
  }
  $env:Path = "$Dir;$env:Path"
}

function Install-Node {
  $node = Find-Node
  if (-not $node) {
    $name = "node-$NodeVersion-win-arm64"
    Say "==> installing Node $NodeVersion ($name.zip) in $Tools"
    $zip = Join-Path $Downloads "$name.zip"
    Get-Verified $NodeUrl $zip $NodeSha256
    Remove-Item -LiteralPath (Join-Path $Tools $name) -Recurse -Force -ErrorAction SilentlyContinue
    Run 'tar.exe' @('-xf', $zip, '-C', $Tools)
    if ($LASTEXITCODE -ne 0) { Fail "could not unpack $zip" }
    Remove-Item -LiteralPath $zip -Force
    $node = Find-Node
    if (-not $node) { Fail "no node.exe $NodeVersion in $(Join-Path $Tools $name) after unpacking" }
  }
  Add-UserPath (Split-Path -Parent $node)
  return $node
}

function Find-VcVarsAll {
  $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
  if (-not (Test-Path -LiteralPath $vswhere)) {
    Fail 'Visual Studio Build Tools are not installed (no vswhere.exe): install VS 2022 Build Tools with "MSVC ARM64 build tools" and "MSVC x64/x86 build tools"'
  }
  # -products * includes Build Tools, which vswhere skips by default. The ARM64 and the
  # ARM64-hosted x64 compilers are proven by Test-Compiler (path and banner).
  $paths = @(Run $vswhere @('-products', '*', '-version', '[17.0,18.0)', '-property', 'installationPath'))
  if ($LASTEXITCODE -ne 0) { Fail 'vswhere failed' }
  foreach ($p in $paths) {
    if (-not $p) { continue }
    $bat = Join-Path $p 'VC\Auxiliary\Build\vcvarsall.bat'
    if (Test-Path -LiteralPath $bat) { return $bat }
  }
  Fail 'no Visual Studio 2022 Build Tools with vcvarsall.bat: install them with "MSVC ARM64 build tools" and "MSVC x64/x86 build tools"'
}

# Runs $Lines in a fresh cmd.exe after `vcvarsall <VcArg>` (one cmd per target, never two
# environments in one session). Returns @(exit status, output lines) with -Capture; else
# the output streams through Say (a function's bare native output would be its return
# value). Each line of $Lines redirects its own stderr to stdout.
function Invoke-VcCmd([string]$VcVars, [string]$VcArg, [string[]]$Lines, [switch]$Capture) {
  New-Item -ItemType Directory -Force -Path $Tmp | Out-Null
  $file = Join-Path $Tmp "vc-$VcArg.cmd"
  $body = @('@echo off', "call `"$VcVars`" $VcArg >nul 2>&1", 'if errorlevel 1 exit /b 1') + $Lines
  Set-Content -LiteralPath $file -Value $body -Encoding ascii
  try {
    if ($Capture) {
      $out = @(Run 'cmd.exe' @('/d', '/c', $file))
      $rc = $LASTEXITCODE
      return , @($rc, $out)
    }
    Run 'cmd.exe' @('/d', '/c', $file) | ForEach-Object { Say $_ }
    return , @($LASTEXITCODE, @())
  } finally {
    Remove-Item -LiteralPath $file -Force -ErrorAction SilentlyContinue
  }
}

# Proves vcvarsall <VcArg> gives the ARM64-hosted compiler for the target and prints it.
function Test-Compiler([string]$VcVars, $T) {
  $r = Invoke-VcCmd $VcVars $T.VcArg @('where cl.exe 2>&1', 'cl.exe 2>&1') -Capture
  $out = $r[1]
  $path = $out | Where-Object { $_ -match '\\cl\.exe$' } | Select-Object -First 1
  $banner = $out | Where-Object { $_ -match 'C/C\+\+ Optimizing Compiler' } | Select-Object -First 1
  $hostDir = 'HostARM64\\' + $T.Cl + '\\cl\.exe$'
  if (-not $path -or $path -notmatch $hostDir) {
    Fail "vcvarsall $($T.VcArg) did not give the ARM64-hosted $($T.Cl) cl.exe (got '$path'): add the matching MSVC build tools"
  }
  if (-not $banner -or $banner -notmatch ('for ' + $T.Cl + '\s*$')) {
    Fail "cl.exe for vcvarsall $($T.VcArg) is not the $($T.Cl) compiler: '$banner'"
  }
  Say "cl.exe (arm64 -> $($T.Cl.ToLower()), vcvarsall $($T.VcArg)): $($banner.Trim())"
  Say "  $path"
}

function Test-OpenSslBuilt([string]$Dir) {
  foreach ($f in 'include\openssl\opensslv.h', 'lib\libcrypto.lib', 'lib\libssl.lib', 'VERSION') {
    if (-not (Test-Path -LiteralPath (Join-Path $Dir $f))) { return $false }
  }
  return ((Get-Content -LiteralPath (Join-Path $Dir 'VERSION') -Raw).Trim() -eq $OpenSslVersion)
}

function Build-OpenSsl([string]$VcVars, $T, [string]$Tarball, [string]$Perl, [string]$Nasm) {
  $dest = Join-Path $OpenSslOut $T.Triple
  if (Test-OpenSslBuilt $dest) {
    Say "==> OpenSSL $OpenSslVersion for $($T.Triple): already built in $dest"
    return
  }
  $work = Join-Path $OpenSslBuild $T.Triple
  $src = Join-Path $work "openssl-$OpenSslVersion"
  Say "==> building OpenSSL $OpenSslVersion for $($T.Triple) ($($T.Config)) in $work"
  Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath $dest -Recurse -Force -ErrorAction SilentlyContinue
  New-Item -ItemType Directory -Force -Path $work | Out-Null
  Run 'tar.exe' @('-xzf', $Tarball, '-C', $work)
  if ($LASTEXITCODE -ne 0) { Fail "could not unpack $Tarball" }
  # The openssl-src crate's configure flags for an MSVC target (default features).
  $configure = @(
    'perl Configure', $T.Config,
    'no-shared no-module no-tests no-comp no-zlib no-zlib-dynamic',
    'no-legacy no-ssl3 no-md2 no-rc5 no-weak-ssl-ciphers no-camellia no-idea no-seed no-capieng',
    "`"--prefix=$($dest -replace '\\', '/')`"", '"--openssldir=SYS$MANAGER:[OPENSSL]"', '--libdir=lib'
  ) -join ' '
  $lines = @(
    "set `"PATH=$(Split-Path -Parent $Perl);$(Split-Path -Parent $Nasm);%PATH%`"",
    "cd /d `"$src`"", 'if errorlevel 1 exit /b 1',
    "$configure 2>&1", 'if errorlevel 1 exit /b 1',
    'findstr /r /c:"^LIB_CFLAGS=.*/Zl" makefile >nul', 'if errorlevel 1 (echo error: the makefile does not compile the libs with /Zl & exit /b 1)',
    'nmake /nologo /S build_libs 2>&1', 'if errorlevel 1 exit /b 1',
    'nmake /nologo /S install_dev 2>&1', 'if errorlevel 1 exit /b 1'
  )
  $r = Invoke-VcCmd $VcVars $T.VcArg $lines
  if ($r[0] -ne 0) { Fail "the OpenSSL build for $($T.Triple) failed (exit $($r[0])); its tree stays in $work" }
  $h = Join-Path $dest 'include\openssl\opensslv.h'
  if (-not (Select-String -LiteralPath $h -Pattern ('OPENSSL_VERSION_STR\s+"' + [regex]::Escape($OpenSslVersion) + '"') -Quiet)) {
    Fail "$h is not OpenSSL $OpenSslVersion"
  }
  foreach ($f in 'lib\libcrypto.lib', 'lib\libssl.lib') {
    if (-not (Test-Path -LiteralPath (Join-Path $dest $f))) { Fail "no $f in $dest after install_dev" }
  }
  # VERSION last: it marks the folder complete.
  Set-Content -LiteralPath (Join-Path $dest 'VERSION') -Value $OpenSslVersion -Encoding ascii
  Remove-Item -LiteralPath $work -Recurse -Force
  Say "==> OpenSSL $OpenSslVersion for $($T.Triple): $dest"
}

try {
  foreach ($d in $Root, $Tools, $Downloads) { New-Item -ItemType Directory -Force -Path $d | Out-Null }
  [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

  $perl = Install-Perl
  $nasm = Install-Nasm
  $node = Install-Node
  $vcvars = Find-VcVarsAll

  $perlLine = @(Run $perl @('-v')) | Where-Object { $_ -match 'This is perl' } | Select-Object -First 1
  if ($LASTEXITCODE -ne 0 -or -not $perlLine) { Fail "$perl does not run" }
  Say "perl: $($perlLine.Trim()) ($perl)"
  $nasmLine = @(Run $nasm @('-v')) | Select-Object -First 1
  if ($LASTEXITCODE -ne 0 -or -not $nasmLine) { Fail "$nasm does not run" }
  Say "nasm: $nasmLine ($nasm)"
  $nodeLine = @(Run $node @('--version')) | Select-Object -First 1
  if ($LASTEXITCODE -ne 0 -or -not $nodeLine) { Fail "$node does not run" }
  Say "node: $nodeLine ($node)"
  Say "vcvarsall: $vcvars"
  foreach ($t in $Targets) { Test-Compiler $vcvars $t }

  if ($OpenSsl) {
    $pending = @($Targets | Where-Object { -not (Test-OpenSslBuilt (Join-Path $OpenSslOut $_.Triple)) })
    $tarball = Join-Path $Downloads "openssl-$OpenSslVersion.tar.gz"
    if ($pending.Count -gt 0) {
      Get-Verified "https://github.com/openssl/openssl/releases/download/openssl-$OpenSslVersion/openssl-$OpenSslVersion.tar.gz" $tarball $OpenSslSha256
      Say "==> openssl-$OpenSslVersion.tar.gz: SHA-256 matches the pin"
    }
    foreach ($t in $Targets) { Build-OpenSsl $vcvars $t $tarball $perl $nasm }
    Remove-Item -LiteralPath $tarball -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $OpenSslBuild -Recurse -Force -ErrorAction SilentlyContinue
  }
  Say 'vm-setup.ps1: done'
  exit 0
} catch {
  Say "error: $($_.Exception.Message)"
  exit 1
}
