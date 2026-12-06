# Obscura camera driver: moves Canon cameras from Windows' own camera driver (WPD) to WinUSB, which
# makes live view much faster, and back again if needed. MIT, github.com/p1e2r/obscura
#
#   camera-driver.ps1 setup    (as administrator, from an installer) copy this script and the driver
#                              tool to %ProgramData%\ObscuraDriver, register the "Obscura camera driver"
#                              task (runs as SYSTEM, any user may start it), then switch the camera now
#   camera-driver.ps1 winusb   switch every plugged-in Canon camera to WinUSB
#   camera-driver.ps1 restore  give the cameras back to Windows' own driver
#   camera-driver.ps1          (the task) do what %ProgramData%\ObscuraDriver\request\mode.txt says
#
# Obscura starts the task by itself when it finds the camera on Windows' driver, and asks for
# "restore" if it can't use the camera on WinUSB, so the camera always keeps working.

param([string]$Mode = '')
$ErrorActionPreference = 'Continue'
$Version = '3'
$Base = Join-Path $env:ProgramData 'ObscuraDriver'
$Task = 'Obscura camera driver'
$Canon = '04A9'
# known Canon cameras (others with a still-image interface work too, when plugged in)
$KnownPids = @('3312', '330D', '3320') # EOS R100, R50, R50 V

New-Item -ItemType Directory -Force -Path (Join-Path $Base 'request') | Out-Null
$LogFile = Join-Path $Base 'camera-driver.log'
function Log($m) {
    $line = "$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') [$Mode] $m"
    Write-Output $line
    try {
        if ((Test-Path $LogFile) -and (Get-Item $LogFile).Length -gt 1MB) { Remove-Item $LogFile -Force }
        Add-Content -Path $LogFile -Value $line -Encoding UTF8
    } catch {}
}

if (-not $Mode) {
    $f = Join-Path $Base 'request\mode.txt'
    $Mode = if (Test-Path $f) { ((Get-Content $f -TotalCount 1) -as [string]).Trim().ToLower() } else { 'winusb' }
    if ($Mode -notin @('winusb', 'restore')) { $Mode = 'winusb' }
}

# Canon cameras plugged in now: the USB device itself (not its interfaces)
function Get-Cameras {
    Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue |
        Where-Object { $_.InstanceId -match "^USB\\VID_$Canon&PID_([0-9A-F]{4})\\" } |
        ForEach-Object {
            $null = $_.InstanceId -match "^USB\\VID_$Canon&PID_([0-9A-F]{4})\\"
            $pid_ = $Matches[1]
            $kids = @(Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue |
                Where-Object { $_.InstanceId -match "^USB\\VID_$Canon&PID_$pid_&MI_00\\" })
            $dev = if ($kids.Count) { $kids[0] } else { $_ }
            $svc = (Get-PnpDeviceProperty -InstanceId $dev.InstanceId -KeyName 'DEVPKEY_Device_Service' -ErrorAction SilentlyContinue).Data
            $still = ($dev.Class -in @('WPD', 'Image')) -or ($svc -eq 'WUDFRd') -or ($svc -eq 'WinUSB')
            [pscustomobject]@{ Pid = $pid_; Id = $dev.InstanceId; Name = $dev.FriendlyName; Service = $svc; Composite = [bool]$kids.Count; StillImage = $still }
        }
}

function Switch-ToWinUsb {
    if (Test-Path (Join-Path $Base 'request\keep-windows-driver.txt')) {
        Log 'WinUSB did not work on this PC before: keeping Windows'' driver (delete request\keep-windows-driver.txt to try again)'
        return
    }
    $tool = Join-Path $Base 'wdi-simple.exe'
    if (-not (Test-Path $tool)) { Log "missing $tool"; return }
    $cams = @(Get-Cameras)
    if (-not $cams.Count) { Log 'no Canon camera plugged in and switched on: will switch it the next time Obscura sees it'; return }
    foreach ($c in $cams) {
        if ($c.Service -eq 'WinUSB') { Log "$($c.Name) ($($c.Id)) already uses WinUSB"; continue }
        if (-not $c.StillImage -and $c.Pid -notin $KnownPids) { Log "skipping $($c.Id): not a camera"; continue }
        Log "switching $($c.Name) ($($c.Id), driver: $($c.Service)) to WinUSB"
        $args_ = @('--vid', "0x$Canon", '--pid', "0x$($c.Pid)", '--type', '0',
            '--name', "Canon EOS camera (Obscura)", '--manufacturer', 'Obscura',
            '--inf', "obscura_canon_$($c.Pid.ToLower()).inf", '--dest', (Join-Path $Base "drivers\$($c.Pid)"),
            '--timeout', '120000', '--log', '2', '--silent')
        if ($c.Composite) { $args_ += @('--iid', '0') }
        $out = & $tool @args_ 2>&1 | Out-String
        Log "driver tool (exit $LASTEXITCODE): $($out.Trim() -replace '\s+', ' ')"
    }
    Start-Sleep -Seconds 3
    foreach ($c in @(Get-Cameras)) { Log "now: $($c.Name) ($($c.Id)) uses $($c.Service)" }
}

function Restore-WindowsDriver {
    $ours = @(Get-ChildItem (Join-Path $env:windir 'INF\oem*.inf') -ErrorAction SilentlyContinue |
        Where-Object { Select-String -Path $_.FullName -Pattern 'Canon EOS camera \(Obscura\)' -Quiet })
    foreach ($c in @(Get-Cameras)) {
        if ($c.Service -eq 'WinUSB') { Log "removing $($c.Id) from WinUSB"; pnputil /remove-device "$($c.Id)" | Out-Null }
    }
    foreach ($inf in $ours) {
        Log "deleting driver package $($inf.Name)"
        $o = pnputil /delete-driver $inf.Name /uninstall /force 2>&1 | Out-String
        Log ($o.Trim() -replace '\s+', ' ')
    }
    pnputil /scan-devices | Out-Null
    Start-Sleep -Seconds 3
    foreach ($c in @(Get-Cameras)) { Log "now: $($c.Name) ($($c.Id)) uses $($c.Service)" }
}

function Install-Task {
    $here = $PSScriptRoot
    foreach ($f in @('camera-driver.ps1', 'wdi-simple.exe', 'LICENSE-libwdi.txt')) {
        $src = Join-Path $here $f
        if (Test-Path $src) { Copy-Item $src (Join-Path $Base $f) -Force }
    }
    # SYSTEM and administrators own the folder; users may only read it, except the request folder
    # (Obscura writes what it wants there). Nobody but administrators can change what SYSTEM runs.
    # administrators own it too: a folder a user made beforehand stays theirs otherwise, and they could
    # swap in their own script for SYSTEM to run
    icacls $Base /setowner '*S-1-5-32-544' /T /C /Q | Out-Null
    icacls $Base /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' /T /C /Q | Out-Null
    icacls (Join-Path $Base 'request') /grant '*S-1-5-32-545:(OI)(CI)M' /T /C /Q | Out-Null

    $script = Join-Path $Base 'camera-driver.ps1'
    $xml = @"
<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Obscura: moves the Canon camera to the faster WinUSB driver (or back). Started by Obscura when needed.</Description>
    <SecurityDescriptor>D:(A;;FA;;;SY)(A;;FA;;;BA)(A;;GRGX;;;AU)</SecurityDescriptor>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger><Enabled>true</Enabled><Delay>PT20S</Delay></LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author"><UserId>S-1-5-18</UserId><RunLevel>HighestAvailable</RunLevel></Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT10M</ExecutionTimeLimit>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>powershell.exe</Command>
      <Arguments>-NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File "$script"</Arguments>
    </Exec>
  </Actions>
</Task>
"@
    Register-ScheduledTask -TaskName $Task -Xml $xml -Force -ErrorAction SilentlyContinue | Out-Null
    if (Get-ScheduledTask -TaskName $Task -ErrorAction SilentlyContinue) {
        Log "task '$Task' registered"
        # only now: Booth Setup sets this up again until it worked
        Set-Content -Path (Join-Path $Base 'version.txt') -Value $Version -Encoding ASCII
    } else { Log "could not register the task: $($Error[0])" }
}

switch ($Mode) {
    'setup'   { Install-Task; Switch-ToWinUsb }
    'winusb'  { Switch-ToWinUsb }
    'restore' { Restore-WindowsDriver }
    default   { Log "unknown mode '$Mode'" }
}
# Obscura may have asked to go back to Windows' driver while this run was switching (the task
# ignores a start while it is still running, so that request would be lost, and the camera left
# on a driver Obscura can't use)
$f = Join-Path $Base 'request\mode.txt'
if ($Mode -ne 'restore' -and (Test-Path $f) -and (((Get-Content $f -TotalCount 1) -as [string]).Trim().ToLower() -eq 'restore')) {
    $Mode = 'restore'
    Log 'asked to go back to Windows'' driver meanwhile'
    Restore-WindowsDriver
}
# the next run (at logon, or started by Obscura) switches to WinUSB again unless asked otherwise
if ($Mode -eq 'restore') { Set-Content -Path (Join-Path $Base 'request\mode.txt') -Value 'winusb' -Encoding ASCII }
