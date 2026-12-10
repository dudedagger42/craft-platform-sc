@echo off
rem Runs the Craft add-ins demo build of SolidCraft with its own settings, recovery and local data,
rem all inside this folder, so an installed SolidCraft is never touched.
setlocal
set "HERE=%~dp0"
set "DATA=%HERE%data"
for %%d in (settings recovery local roaming) do if not exist "%DATA%\%%d" mkdir "%DATA%\%%d"
rem Unsigned add-ins start only with Preferences > Add-ins > "Developer add-ins" on; this turns it on for the
rem demo's own settings folder whenever the file is missing (the first start, or after deleting "data").
if not exist "%DATA%\settings\addins.json" >"%DATA%\settings\addins.json" echo {"developer_addins": true}
set "SOLIDCRAFT_SETTINGS_DIR=%DATA%\settings"
set "SOLIDCRAFT_RECOVERY_DIR=%DATA%\recovery"
set "LOCALAPPDATA=%DATA%\local"
set "APPDATA=%DATA%\roaming"
set "SOLIDCRAFT_ADDINS=%HERE%addins"
set "SOLIDCRAFT_NO_TELEMETRY=1"
set "SOLIDCRAFT_UPDATE_CHECK=0"
start "" "%HERE%solidcraft\solidcraft.exe" "%HERE%designs\bracket.solidcraft"
