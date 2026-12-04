<#
.SYNOPSIS
  Installs, upgrades and uninstalls the chook MSI silently and checks each
  step: files, PATH entry, Add/Remove Programs data, a fresh shell finding
  chook, the desktop app chook-gui.exe and both Start menu entries, and
  that uninstalling leaves nothing behind.

.DESCRIPTION
  Per-user install by default (no admin rights needed). With -OldMsi, that
  package is installed first and -Msi must replace it (major upgrade).
  Pass -InstallDir to install somewhere else than the default folder, and
  -ExeVersion when `chook --version` reports another version than the MSI
  (pre-releases: 1.0.0-rc.1 is packaged as MSI version 1.0.0).
  Exits with 1 on the first failed check.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File test-msi.ps1 `
    -Msi chook-0.2.10-x86_64.msi -OldMsi chook-0.2.10-x86_64.msi
#>
param(
  [Parameter(Mandatory = $true)] [string] $Msi,
  [string] $OldMsi,
  [string] $InstallDir,
  [string] $ExeVersion,
  [string] $LogDir = $env:TEMP
)

$ErrorActionPreference = 'Stop'
$UpgradeCode = '{4FA11303-5328-4C07-9645-012D08ED5754}'
$DefaultDir = Join-Path $env:LOCALAPPDATA 'Programs\chook'
$Dir = if ($InstallDir) { $InstallDir.TrimEnd('\') } else { $DefaultDir }
$Installer = New-Object -ComObject WindowsInstaller.Installer
$Programs = [Environment]::GetFolderPath('Programs')
$Shortcut = Join-Path $Programs 'chook.lnk'
$GuiShortcut = Join-Path $Programs 'chook desktop.lnk'

function Fail([string] $Message) {
  Write-Host "FAIL: $Message"
  exit 1
}

function Pass([string] $Message) {
  Write-Host "ok: $Message"
}

# Product codes of installed chook versions (any version, this user).
# Callers wrap the result in @(): PowerShell unrolls a one-element array.
function Get-ChookProducts {
  foreach ($code in $Installer.RelatedProducts($UpgradeCode)) { $code }
}

# The ProductVersion of the MSI file $Package.
function Get-MsiVersion([string] $Package) {
  $db = $Installer.OpenDatabase((Resolve-Path $Package).Path, 0)
  $view = $db.OpenView(
    "SELECT Value FROM Property WHERE Property = 'ProductVersion'")
  [void] $view.Execute()
  $view.Fetch().StringData(1)
}

function Get-ProductInfo([string] $Code, [string] $Name) {
  $Installer.ProductInfo($Code, $Name)
}

# The user PATH entries that point at the install folder.
function Get-PathEntries {
  $path = [Environment]::GetEnvironmentVariable('Path', 'User')
  ($path -split ';') | Where-Object { $_.TrimEnd('\') -eq $Dir }
}

# Runs chook as a newly opened terminal finds it: with PATH rebuilt from
# the registry.
function Invoke-FreshChook([string[]] $Arguments) {
  $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
  $user = [Environment]::GetEnvironmentVariable('Path', 'User')
  $saved = $env:Path
  try {
    $env:Path = "$machine;$user"
    $exe = (Get-Command chook -CommandType Application -ErrorAction Stop |
      Select-Object -First 1).Source
    $output = & $exe @Arguments 2>&1 | Out-String
    return @{ Exe = $exe; Output = $output; Code = $LASTEXITCODE }
  } finally {
    $env:Path = $saved
  }
}

function Invoke-Msiexec([string[]] $Arguments, [string] $Log) {
  $all = $Arguments + @('/qn', '/norestart', '/l*v', (Join-Path $LogDir $Log))
  $p = Start-Process msiexec.exe -ArgumentList $all -Wait -PassThru
  return $p.ExitCode
}

# Runs the desktop app with $Arguments and returns what it printed. It is
# a window program (no console), so its output is redirected to a file.
function Invoke-Gui([string[]] $Arguments) {
  $out = Join-Path $LogDir 'chook-gui-out.txt'
  $p = Start-Process (Join-Path $Dir 'chook-gui.exe') -ArgumentList $Arguments `
    -RedirectStandardOutput $out -NoNewWindow -Wait -PassThru
  $text = (Get-Content -Raw $out).Trim()
  Remove-Item $out
  return @{ Output = $text; Code = $p.ExitCode }
}

# Checks the Start menu entry $Path: it runs $Target with $Arguments and
# shows the icon cached by Windows Installer.
function Test-Shortcut([string] $Path, [string] $Target, [string] $Arguments) {
  if (-not (Test-Path $Path)) { Fail "no Start menu entry $Path" }
  $lnk = (New-Object -ComObject WScript.Shell).CreateShortcut($Path)
  if ($lnk.TargetPath -ne $Target) {
    Fail "$Path`: target $($lnk.TargetPath), expected $Target"
  }
  if ($lnk.Arguments -ne $Arguments) {
    Fail "$Path`: arguments $($lnk.Arguments)"
  }
  if (-not $lnk.IconLocation.StartsWith(
      (Join-Path $env:APPDATA 'Microsoft\Installer'))) {
    Fail "$Path`: icon $($lnk.IconLocation)"
  }
  Pass ("Start menu: $Path -> $($lnk.TargetPath) $($lnk.Arguments), " +
    "icon $($lnk.IconLocation)")
}

function Install-Package([string] $Package, [string] $Log) {
  $msiArgs = @('/i', "`"$((Resolve-Path $Package).Path)`"")
  if ($InstallDir) { $msiArgs += "INSTALLDIR=`"$InstallDir\`"" }
  $code = Invoke-Msiexec $msiArgs $Log
  if ($code -ne 0) { Fail "msiexec /i $Package exited with $code (log: $Log)" }
  Pass "silent install of $(Split-Path $Package -Leaf)"
}

# Checks an installed package of MSI version $Version. With $Expected,
# chook --version and chook-gui --version must print that version (an
# upgrade test package may reuse newer programs, so the old package passes
# none).
function Test-Installed([string] $Version, [string] $Expected) {
  $products = @(Get-ChookProducts)
  if ($products.Count -ne 1) {
    Fail "expected one installed chook, found $($products.Count)"
  }
  $code = $products[0]
  $installed = Get-ProductInfo $code 'VersionString'
  if ($installed -ne $Version) {
    Fail "installed version is $installed, expected $Version"
  }
  $publisher = Get-ProductInfo $code 'Publisher'
  $url = Get-ProductInfo $code 'URLInfoAbout'
  $context = Get-ProductInfo $code 'AssignmentType'
  Pass ("Add/Remove Programs: chook $installed, publisher '$publisher', " +
    "$url, assignment $context (0 = per user)")
  if ($publisher -ne 'Karl Ruskowski') { Fail "publisher is '$publisher'" }
  if ($url -ne 'https://github.com/KRuskowski/chook') { Fail "URL is $url" }
  if ($context -ne '0') { Fail 'not installed per user' }

  foreach ($file in 'chook.exe', 'chook-gui.exe', 'LICENSE.txt',
    'README.md', 'CHANGELOG.md', 'completions\_chook.ps1') {
    if (-not (Test-Path (Join-Path $Dir $file))) { Fail "missing $file" }
  }
  Pass "files in $Dir"

  $entries = @(Get-PathEntries)
  if ($entries.Count -ne 1) {
    Fail "user PATH has $($entries.Count) entries for $Dir"
  }
  Pass "user PATH contains $($entries[0]) once"

  $run = Invoke-FreshChook @('--version')
  if ($run.Exe.TrimEnd('\') -ne (Join-Path $Dir 'chook.exe')) {
    Fail "a new shell finds $($run.Exe)"
  }
  # Built from a git checkout, chook names its commit after the version:
  # chook 0.2.3 (abc1234).
  $want = '^chook ' + [regex]::Escape($Expected) + '( \([0-9a-f]+\))?$'
  if ($Expected -and $run.Output.Trim() -notmatch $want) {
    Fail "chook --version printed '$($run.Output.Trim())'"
  }
  Pass "new shell: chook --version -> $($run.Output.Trim())"
  $run = Invoke-FreshChook @('--providers')
  if ($run.Code -ne 0 -or $run.Output -notmatch 'openai') {
    Fail "chook --providers failed: $($run.Output)"
  }
  Pass 'chook --providers'

  $comspec = [Environment]::GetEnvironmentVariable('ComSpec', 'Machine')
  $comspec = [Environment]::ExpandEnvironmentVariables($comspec)
  $exe = Join-Path $Dir 'chook.exe'
  Test-Shortcut $Shortcut $comspec "/k cd /d `"%USERPROFILE%`" & `"$exe`""

  $run = Invoke-Gui @('--version')
  if ($run.Code -ne 0) { Fail "chook-gui --version exited with $($run.Code)" }
  if ($Expected -and $run.Output -ne "chook-gui $Expected") {
    Fail "chook-gui --version printed '$($run.Output)'"
  }
  Pass "chook-gui --version -> $($run.Output)"
  Test-Shortcut $GuiShortcut (Join-Path $Dir 'chook-gui.exe') ''
  $icon = [Environment]::ExpandEnvironmentVariables(
    (Get-ProductInfo $code 'ProductIcon'))
  if (-not $icon -or -not (Test-Path $icon)) {
    Fail "no Add/Remove Programs icon ('$icon')"
  }
  Pass "Add/Remove Programs icon: $icon"
  return $code
}

if (@(Get-ChookProducts).Count -ne 0) {
  Fail 'chook is already installed; uninstall it first'
}
$newVersion = Get-MsiVersion $Msi

if ($OldMsi) {
  $oldVersion = Get-MsiVersion $OldMsi
  Write-Host "--- install $oldVersion"
  Install-Package $OldMsi 'chook-old-install.log'
  $oldCode = Test-Installed $oldVersion
  Write-Host "--- upgrade $oldVersion -> $newVersion"
}
else {
  Write-Host "--- install $newVersion"
}
Install-Package $Msi 'chook-install.log'
if (-not $ExeVersion) { $ExeVersion = $newVersion }
$code = Test-Installed $newVersion $ExeVersion
if ($OldMsi -and $code -eq $oldCode) {
  Fail 'the product code did not change; no major upgrade happened'
}

Write-Host '--- uninstall'
$exit = Invoke-Msiexec @('/x', $code) 'chook-uninstall.log'
if ($exit -ne 0) { Fail "msiexec /x exited with $exit" }
if (@(Get-ChookProducts).Count -ne 0) {
  Fail 'still registered as installed'
}
if (Test-Path $Dir) { Fail "$Dir still exists" }
if (@(Get-PathEntries).Count -ne 0) { Fail 'the PATH entry is still there' }
if (Test-Path 'HKCU:\Software\chook') { Fail 'HKCU\Software\chook remains' }
foreach ($lnk in $Shortcut, $GuiShortcut) {
  if (Test-Path $lnk) { Fail "the Start menu entry $lnk remains" }
}
$iconCache = Join-Path $env:APPDATA "Microsoft\Installer\$code"
if (Test-Path $iconCache) { Fail "the cached icons in $iconCache remain" }
Pass ('uninstall removed the files, the folder, the PATH entry, the Start ' +
  'menu entries, the cached icons and the key')
Write-Host 'PASS'
