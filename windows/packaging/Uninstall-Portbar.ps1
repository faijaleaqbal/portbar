# Removes only the optional per-user installation and shortcut; keeps settings and logs.
[CmdletBinding()]
param()
$ErrorActionPreference='Stop'
$install=Join-Path $env:LOCALAPPDATA 'Programs\Portbar'
$target=Join-Path $install 'portbar.exe'
if(@(Get-Process portbar -ErrorAction SilentlyContinue | Where-Object {$_}).Count){throw 'Quit Portbar and stop managed scripts before uninstalling.'}
$key='HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$registered=(Get-ItemProperty -LiteralPath $key -Name Portbar -ErrorAction SilentlyContinue).Portbar
if($registered -eq ('"'+$target+'" --startup')){Remove-ItemProperty -LiteralPath $key -Name Portbar}
$link=Join-Path ([Environment]::GetFolderPath('Programs')) 'Portbar.lnk'
if(Test-Path -LiteralPath $link){$shortcut=(New-Object -ComObject WScript.Shell).CreateShortcut($link);if($shortcut.TargetPath -eq $target){Remove-Item -LiteralPath $link}}
if(Test-Path -LiteralPath $target -PathType Leaf){if((Get-Item -LiteralPath $target).VersionInfo.ProductName -ne 'Portbar'){throw 'Unexpected executable; not removing it.'};Remove-Item -LiteralPath $target}
Write-Host 'Portbar installation removed. Preferences and run logs remain in AppData.'
