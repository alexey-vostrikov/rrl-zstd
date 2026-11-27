<#
  Runs once per machine at startup, from NETLOGON.
#>
param([string]$Domain = $env:USERDNSDOMAIN)
$ErrorActionPreference = 'Stop'
$log = Join-Path $env:ProgramData 'rrl-setup.log'
function Write-Log($msg) {
    $line = '{0} {1}' -f (Get-Date -Format o), $msg
    Add-Content -Path $log -Value $line
}
Write-Log "joining domain $Domain"
$reg = 'HKLM:\SOFTWARE\Policies\SkalaR\Client'
New-Item -Path $reg -Force | Out-Null
Set-ItemProperty -Path $reg -Name 'Domain' -Value $Domain
Set-ItemProperty -Path $reg -Name 'LdapServer' -Value "ldap://$Domain"
Set-ItemProperty -Path $reg -Name 'Ssysvol' -Value "\\$Domain\SYSVOL"
foreach ($svc in 'LanmanWorkstation','LanmanServer') {
    Write-Log "configuring $svc"
    Set-Service -Name $svc -StartupType Automatic
    Restart-Service -Name $svc -Force
}
Write-Log 'done'
