@echo off
rem Logon script distributed through NETLOGON.
setlocal
if "%LOGONSERVER%"=="" goto :end
net use \\%LOGONSERVER%\dfs-public /persistent:no >nul 2>&1
net use \\%LOGONSERVER%\dfs-departments /persistent:no >nul 2>&1
net use \\%LOGONSERVER%\dfs-profiles /persistent:no >nul 2>&1
net use \\%LOGONSERVER%\dfs-archive /persistent:no >nul 2>&1
rundll32 printui.dll,PrintUIEntry /in /n "\\print01\PRN-FLOOR-1"
rundll32 printui.dll,PrintUIEntry /in /n "\\print01\PRN-FLOOR-2"
rundll32 printui.dll,PrintUIEntry /in /n "\\print02\PRN-ACCOUNTING"
if exist "%LOGONSERVER%\NETLOGON\%USERNAME%.bat" call "%LOGONSERVER%\NETLOGON\%USERNAME%.bat"
:end
endlocal
exit /b 0
