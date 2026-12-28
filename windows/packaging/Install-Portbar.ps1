# Optional per-user installation. The portable ZIP also runs without installation.
[CmdletBinding()]
param()
$ErrorActionPreference='Stop'
$source=Join-Path $PSScriptRoot 'portbar.exe'
if(-not (Test-Path -LiteralPath $source -PathType Leaf)){throw 'Extract the complete Portbar ZIP first.'}
if((Get-Item -LiteralPath $source).VersionInfo.ProductName -ne 'Portbar'){throw 'This is not a Portbar executable.'}
$install=Join-Path $env:LOCALAPPDATA 'Programs\Portbar'
$target=Join-Path $install 'portbar.exe'
if(@(Get-Process portbar -ErrorAction SilentlyContinue | Where-Object {$_}).Count){throw 'Quit Portbar and stop managed scripts before installing or upgrading.'}
[void](New-Item -ItemType Directory -Path $install -Force)
Copy-Item -LiteralPath $source -Destination $target -Force
$link=Join-Path ([Environment]::GetFolderPath('Programs')) 'Portbar.lnk'
$shell=New-Object -ComObject WScript.Shell
$shortcut=$shell.CreateShortcut($link)
$shortcut.TargetPath=$target
$shortcut.WorkingDirectory=$install
$shortcut.IconLocation="$target,0"
$shortcut.Save()
Start-Process -FilePath $target -WindowStyle Hidden
Write-Host 'Portbar installed for your account. Find the dot-grid icon in the Windows system tray. Start with Windows is opt-in from Preferences.'
