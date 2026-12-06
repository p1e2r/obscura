# Obscura camera driver: moves Canon cameras from Windows' own camera driver (WPD) to WinUSB, which
# makes live view much faster, and back again if needed. MIT, github.com/p1e2r/obscura
#
#   camera-driver.ps1 setup    (as administrator, from an installer) copy this script and the driver
#                              tool to %ProgramData%\ObscuraDriver, register the "Obscura camera driver"
#                              task (runs as SYSTEM, any user may start it), then switch the camera now
#   camera-driver.ps1 install  (as administrator, asked for by hand, e.g. from an app's settings) the same
#                              as setup, but also when WinUSB was given up on before, and it reports
#                              exactly what happened in last-result.json
#   camera-driver.ps1 winusb   switch every plugged-in Canon camera to WinUSB
#   camera-driver.ps1 restore  give the cameras back to Windows' own driver (-Keep: and stay there,
#                              Obscura stops asking for WinUSB until "allow" or "install")
#   camera-driver.ps1 allow    (as administrator) WinUSB may be tried again (deletes keep-windows-driver.txt)
#   camera-driver.ps1 status   (any user, changes nothing) what the camera and the driver setup look
#                              like now, as JSON
#   camera-driver.ps1          (the task) do what %ProgramData%\ObscuraDriver\request\mode.txt says
#
# -RunId <id>: write the outcome to %ProgramData%\ObscuraDriver\last-result.json (with that id), for a
# caller that started this elevated and can't read its output.
#
# Obscura starts the task by itself when it finds the camera on Windows' driver, and asks for
# "restore" if it can't use the camera on WinUSB, so the camera always keeps working.
# (ASCII only: Windows PowerShell reads a script without a BOM in the PC's own code page.)

param([string]$Mode = '', [string]$RunId = '', [switch]$Keep)
$ErrorActionPreference = 'Continue'
# (progress records come out as CLIXML noise when the output is redirected)
$ProgressPreference = 'SilentlyContinue'
$Version = '5'
$Base = Join-Path $env:ProgramData 'ObscuraDriver'
$Task = 'Obscura camera driver'
$Canon = '04A9'
# known Canon cameras (others with a still-image interface work too, when plugged in)
$KnownPids = @('3312', '330D', '3320') # EOS R100, R50, R50 V
$KeepFile = Join-Path $Base 'request\keep-windows-driver.txt'
$LogFile = Join-Path $Base 'camera-driver.log'

# The 32-bit PowerShell on 64-bit Windows (started by a 32-bit installer) has no pnputil, and its
# driver installs go through WOW64: run this again in the 64-bit one. (sysnative only exists for
# 32-bit programs, which is what this is then.)
if ($env:PROCESSOR_ARCHITEW6432 -and -not $env:OBSCURA_DRIVER_RELAUNCHED) {
    $ps64 = Join-Path $env:windir 'sysnative\WindowsPowerShell\v1.0\powershell.exe'
    if (Test-Path $ps64) {
        $env:OBSCURA_DRIVER_RELAUNCHED = '1'
        $a = @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-WindowStyle', 'Hidden', '-File', $PSCommandPath)
        if ($Mode) { $a += $Mode }
        if ($RunId) { $a += @('-RunId', $RunId) }
        if ($Keep) { $a += '-Keep' }
        & $ps64 @a
        exit $LASTEXITCODE
    }
}

$Mode = $Mode.Trim().ToLower()
$ReadOnly = $Mode -eq 'status'
if (-not $ReadOnly) { New-Item -ItemType Directory -Force -Path (Join-Path $Base 'request') | Out-Null }

function Log($m) {
    $line = "$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') [$Mode] $m"
    if ($ReadOnly) { return }
    Write-Host $line # (not Write-Output: that would become part of what the calling function returns)
    try {
        if ((Test-Path $LogFile) -and (Get-Item $LogFile).Length -gt 1MB) { Remove-Item $LogFile -Force }
        Add-Content -Path $LogFile -Value $line -Encoding UTF8
    } catch {}
}
function Is-Admin {
    try {
        $p = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
        return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    } catch { return $null }
}

if (-not $Mode) {
    $f = Join-Path $Base 'request\mode.txt'
    $Mode = if (Test-Path $f) { ((Get-Content $f -TotalCount 1) -as [string]).Trim().ToLower() } else { 'winusb' }
    if ($Mode -notin @('winusb', 'restore')) { $Mode = 'winusb' }
}

function Prop($id, $key) {
    (Get-PnpDeviceProperty -InstanceId $id -KeyName $key -ErrorAction SilentlyContinue).Data
}
function Driver-Kind($svc, $class) {
    if ($svc -eq 'WinUSB') { return 'winusb' }
    if ($svc -like 'WUDF*' -or $class -in @('WPD', 'Image')) { return 'windows' }
    if (-not $svc) { return 'none' }
    return 'other'
}

# Every Canon USB device plugged in now (the device itself, not its interfaces). Id is what gets the
# driver: the still-image interface of a composite device, else the device.
function Get-CanonDevices {
    $all = @(Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue |
        Where-Object { $_.InstanceId -match "^USB\\VID_$Canon&PID_[0-9A-F]{4}" })
    foreach ($d in $all) {
        if ($d.InstanceId -notmatch "^USB\\VID_$Canon&PID_([0-9A-F]{4})\\") { continue }
        $pid_ = $Matches[1].ToUpper()
        $kids = @($all | Where-Object { $_.InstanceId -match "^USB\\VID_$Canon&PID_$pid_&MI_([0-9A-F]{2})\\" })
        $dev = $d; $iid = $null; $noStill = $false
        # what each interface node of a composite is (for the log and the status)
        $functions = @($kids | Sort-Object InstanceId | ForEach-Object {
                $null = $_.InstanceId -match '&MI_([0-9A-F]{2})\\'
                $ks = Prop $_.InstanceId 'DEVPKEY_Device_Service'
                "MI_$($Matches[1]) $($_.FriendlyName) ($(if ($ks) { $ks } else { 'no driver' }))"
            }) -join '; '
        if ($kids.Count) {
            # the still-image (PTP) interface: USB class 06, or the one Windows calls a camera. Never
            # another function (webcam, audio, the smartphone connection): none of those is the camera.
            $pick = $kids | Where-Object { (@(Prop $_.InstanceId 'DEVPKEY_Device_CompatibleIds') -join ' ') -match 'Class_06' } | Select-Object -First 1
            if (-not $pick) { $pick = $kids | Where-Object { $_.Class -in @('WPD', 'Image') } | Select-Object -First 1 }
            if ($pick) {
                $dev = $pick
                $null = $dev.InstanceId -match '&MI_([0-9A-F]{2})\\'
                $iid = [Convert]::ToInt32($Matches[1], 16)
            } else { $noStill = $true }
        }
        $svc = Prop $dev.InstanceId 'DEVPKEY_Device_Service'
        $compat = @(Prop $dev.InstanceId 'DEVPKEY_Device_CompatibleIds') -join ' '
        $problem = Prop $dev.InstanceId 'DEVPKEY_Device_ProblemCode'
        $printer = ($d.Class -in @('Printer', 'PrintQueue')) -or ($svc -eq 'usbprint') -or ($compat -match 'Class_07')
        $still = (-not $noStill) -and (($dev.Class -in @('WPD', 'Image')) -or ($svc -like 'WUDF*') -or ($svc -eq 'WinUSB') -or ($compat -match 'Class_06'))
        [pscustomobject]@{
            Pid = $pid_; Id = $dev.InstanceId; Device = $d.InstanceId; Name = $dev.FriendlyName; Service = $svc
            Class = $dev.Class; Status = [string]$dev.Status; Problem = $(if ($problem) { [int]$problem } else { 0 })
            Composite = [bool]$kids.Count; Iid = $iid; StillImage = [bool]$still; Known = ($pid_ -in $KnownPids)
            Printer = [bool]$printer; Driver = (Driver-Kind $svc $dev.Class); NoStill = $noStill; Functions = $functions
        }
    }
}
# the Canon cameras among them (a Canon printer is not one)
# (a known camera model counts even without a driver, but not a composite that shows no camera function)
function Get-Cameras { @(Get-CanonDevices | Where-Object { -not $_.Printer -and ($_.StillImage -or ($_.Known -and -not $_.NoStill)) }) }
# Canon devices that are not cameras right now: a camera in another USB mode (webcam / movie / PC
# connection off), or a Canon printer
function Get-OtherCanon { @(Get-CanonDevices | Where-Object { -not $_.Printer -and -not ($_.StillImage -or ($_.Known -and -not $_.NoStill)) }) }

# Memory integrity (HVCI) on: Windows may refuse to load drivers it does not trust
function Get-Hvci {
    try {
        $v = Get-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity' -Name Enabled -ErrorAction Stop
        return [bool]$v.Enabled
    } catch { return $null }
}

function Test-Task {
    if (Get-Command Get-ScheduledTask -ErrorAction SilentlyContinue) {
        if (Get-ScheduledTask -TaskName $Task -ErrorAction SilentlyContinue) { return $true }
    }
    $null = schtasks /query /tn $Task 2>&1
    return ($LASTEXITCODE -eq 0)
}

# libwdi's error codes (wdi-simple.exe's exit code), in plain words
$WdiErrors = @{
    -1 = 'input/output error'; -2 = 'invalid parameter'; -3 = 'access denied'
    -4 = 'the camera was not found (unplugged or switched off during the install)'
    -5 = 'a file or the camera was not found'; -6 = 'busy: another driver install is running'
    -7 = 'timed out'; -8 = 'overflow'; -9 = 'Windows is installing another driver right now'
    -10 = 'interrupted'; -11 = 'out of resources'
    -12 = 'Windows refused the driver (not supported, or its certificate is not trusted)'
    -13 = 'the driver already exists'; -14 = 'the driver signature was refused or the install was cancelled'
    -15 = 'needs administrator rights'; -16 = 'wrong (32-bit) driver tool'; -17 = 'bad driver file (INF)'
    -18 = 'the driver catalog is missing'; -19 = 'Windows is set to refuse unsigned drivers'; -99 = 'other error'
}
function Wdi-Reason([int]$code) {
    switch ($code) {
        0 { 'ok' }
        { $_ -in @(-4, -5) } { 'no-camera' }
        { $_ -in @(-6, -9, -7) } { 'busy' }
        { $_ -in @(-12, -14, -18, -19) } { 'blocked' }
        { $_ -in @(-3, -15) } { 'needs-admin' }
        default { 'failed' }
    }
}
# Device Manager problem codes that mean Windows would not load the driver
$BlockedProblems = @(31, 39, 48, 52)

function Invoke-Tool($exe, [string[]]$argv) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $exe
    $psi.Arguments = ($argv | ForEach-Object { if ($_ -match '[\s"]') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ } }) -join ' '
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    try { $p = [System.Diagnostics.Process]::Start($psi) } catch { return @{ Code = -99; Text = "could not start the driver tool: $($_.Exception.Message)" } }
    $o = $p.StandardOutput.ReadToEndAsync()
    $e = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit(300000)) {
        try { $p.Kill() } catch {}
        return @{ Code = -7; Text = 'the driver tool did not finish within 5 minutes' }
    }
    $p.WaitForExit()
    return @{ Code = $p.ExitCode; Text = (($o.Result + "`n" + $e.Result).Trim()) }
}

function Wait-Driver($want, [int]$seconds) {
    $until = (Get-Date).AddSeconds($seconds)
    do {
        $cams = @(Get-Cameras)
        if ($cams.Count -and -not @($cams | Where-Object { $_.Driver -ne $want }).Count) { return $cams }
        Start-Sleep -Seconds 1
    } while ((Get-Date) -lt $until)
    return @(Get-Cameras)
}

# -> @{ Reason; Code; Raw; Message; Problem }. Reason: ok, already, kept, no-camera, other-mode,
# no-tool, busy, blocked, needs-admin, not-applied, failed
function Switch-ToWinUsb {
    if (Test-Path $KeepFile) {
        Log 'WinUSB did not work on this PC before: keeping Windows'' driver (delete request\keep-windows-driver.txt to try again)'
        return @{ Reason = 'kept'; Message = (Get-Content $KeepFile -TotalCount 1 -ErrorAction SilentlyContinue) }
    }
    $tool = Join-Path $Base 'wdi-simple.exe'
    if (-not (Test-Path $tool)) { Log "missing $tool"; return @{ Reason = 'no-tool'; Message = "missing $tool" } }
    $cams = @(Get-Cameras)
    if (-not $cams.Count) {
        $other = @(Get-OtherCanon)
        if ($other.Count) {
            $o = $other[0]
            $f = if ($o.Functions) { "; its functions: $($o.Functions)" } else { '' }
            Log "a Canon is plugged in but shows no camera (still-image) function: $($o.Name) ($($o.Device), class $($o.Class))$f. On the camera set the USB connection to Computer (not smartphone or webcam), then plug it in again"
            return @{ Reason = 'other-mode'; Message = "$($o.Name) ($($o.Device))$f" }
        }
        Log 'no Canon camera plugged in and switched on: will switch it the next time Obscura sees it'
        return @{ Reason = 'no-camera' }
    }
    $res = @{ Reason = 'already'; Raw = '' }
    foreach ($c in $cams) {
        if ($c.Service -eq 'WinUSB') { Log "$($c.Name) ($($c.Id)) already uses WinUSB"; continue }
        if ($c.Service -in @('libusbK', 'libusb0')) { Remove-ForeignDriver $c }
        Log "switching $($c.Name) ($($c.Id), driver: $($c.Service), class: $($c.Class)) to WinUSB"
        # what Zadig does: an INF for this camera that uses Windows' own WinUSB, a catalog signed with a
        # certificate made for it (installed as trusted on this PC), then the install for the device
        $args_ = @('--vid', "0x$Canon", '--pid', "0x$($c.Pid)", '--type', '0',
            '--name', 'Canon EOS camera (Obscura)', '--manufacturer', 'Obscura',
            '--inf', "obscura_canon_$($c.Pid.ToLower()).inf", '--dest', (Join-Path $Base "drivers\$($c.Pid)"),
            '--timeout', '120000', '--log', '1')
        if ($c.Composite -and $null -ne $c.Iid) { $args_ += @('--iid', [string]$c.Iid) }
        $r = Invoke-Tool $tool $args_
        $code = [int]$r.Code
        # (libwdi's codes are negative; where exit codes are one byte, -12 comes back as 244)
        if ($code -ge 128 -and $code -le 255) { $code -= 256 }
        $text = ($r.Text -replace '\s+', ' ').Trim()
        $plain = if ($code -eq 0) { 'success' } elseif ($WdiErrors.ContainsKey($code)) { $WdiErrors[$code] } else { "error $code" }
        Log "driver tool (exit $code, $plain): $text"
        $res = @{ Reason = (Wdi-Reason $code); Code = $code; Raw = $text; Message = $plain }
        if ($code -ne 0) { break }
    }
    if ($res.Reason -eq 'already') { return $res }
    # Windows normally restarts the camera on the new driver by itself; if not, restart it and look again
    $now = Wait-Driver 'winusb' 8
    if (@($now | Where-Object { $_.Driver -ne 'winusb' }).Count) {
        foreach ($c in $now) { if ($c.Driver -ne 'winusb') { Log "restarting $($c.Id)"; pnputil /restart-device "$($c.Id)" 2>&1 | Out-Null } }
        pnputil /scan-devices 2>&1 | Out-Null
        $now = Wait-Driver 'winusb' 10
    }
    foreach ($c in $now) { Log "now: $($c.Name) ($($c.Id)) uses $($c.Service)$(if ($c.Problem) { ", problem code $($c.Problem)" })" }
    $bad = @($now | Where-Object { $_.Driver -ne 'winusb' })
    $blocked = @($now | Where-Object { $_.Problem -in $BlockedProblems })
    if ($blocked.Count) {
        $res.Reason = 'blocked'; $res.Problem = $blocked[0].Problem
        Log "Windows does not load the driver (problem code $($blocked[0].Problem))"
    } elseif ($res.Reason -eq 'ok' -and -not $now.Count) {
        $res.Reason = 'no-camera'
    } elseif ($res.Reason -eq 'ok' -and $bad.Count) {
        $res.Reason = 'not-applied'
    }
    return $res
}

# The driver packages Obscura or Zadig put on a Canon camera: ours, and libwdi/libusbK/libusb0 ones
# for VID 04A9.
function Get-CameraInfs {
    @(Get-ChildItem (Join-Path $env:windir 'INF\oem*.inf') -ErrorAction SilentlyContinue |
        Where-Object {
            (Select-String -Path $_.FullName -Pattern 'Canon EOS camera \(Obscura\)' -Quiet) -or
            ((Select-String -Path $_.FullName -Pattern 'libwdi|libusbK|libusb0|libusb-win32' -Quiet) -and (Select-String -Path $_.FullName -Pattern "VID_$Canon" -Quiet))
        })
}
# Takes a driver Zadig left on the camera (libusbK, libusb0) off it, before WinUSB goes on.
function Remove-ForeignDriver($c) {
    Log "removing $($c.Id) from $($c.Service) (left by Zadig or another tool) first"
    pnputil /remove-device "$($c.Id)" 2>&1 | Out-Null
    foreach ($inf in @(Get-CameraInfs | Where-Object { (Select-String -Path $_.FullName -Pattern 'libusbK|libusb0|libusb-win32' -Quiet) })) {
        $o = pnputil /delete-driver $inf.Name /uninstall /force 2>&1 | Out-String
        Log "deleting driver package $($inf.Name): $($o.Trim() -replace '\s+', ' ')"
    }
    pnputil /scan-devices 2>&1 | Out-Null
    Start-Sleep -Seconds 3
}

# -> @{ Reason = restored | no-camera | failed; Message }
function Restore-WindowsDriver {
    $ours = Get-CameraInfs
    foreach ($c in @(Get-Cameras)) {
        # also the other drivers Zadig can put on it (libusbK, libusb0), and an interface left with
        # no driver at all: removed, and the rescan gives it Windows' camera driver again
        if ($c.Service -in @('WinUSB', 'libusbK', 'libusb0') -or $c.Driver -eq 'none') {
            Log "removing $($c.Id) from $(if ($c.Service) { $c.Service } else { 'no driver' })"
            pnputil /remove-device "$($c.Id)" 2>&1 | Out-Null
        }
    }
    # WinUSB / libusbK / libusb0 on any other function of a Canon (Zadig on the wrong interface, e.g.
    # the smartphone connection), and a composite Canon whose camera function Windows did not make a
    # device for: removed too, the rescan starts them over
    foreach ($k in @(Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -match "^USB\\VID_$Canon&PID_[0-9A-F]{4}&MI_" })) {
        $ks = Prop $k.InstanceId 'DEVPKEY_Device_Service'
        if ($ks -in @('WinUSB', 'libusbK', 'libusb0')) { Log "removing $($k.InstanceId) ($($k.FriendlyName)) from $ks"; pnputil /remove-device "$($k.InstanceId)" 2>&1 | Out-Null }
    }
    foreach ($o in @(Get-OtherCanon | Where-Object { $_.NoStill })) {
        Log "removing $($o.Device) (no camera function: $($o.Functions)) so Windows sets it up again"
        pnputil /remove-device "$($o.Device)" /subtree 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { pnputil /remove-device "$($o.Device)" 2>&1 | Out-Null } # (older pnputil: no /subtree)
    }
    $fail = ''
    foreach ($inf in $ours) {
        Log "deleting driver package $($inf.Name)"
        $o = pnputil /delete-driver $inf.Name /uninstall /force 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0) { $fail = ($o.Trim() -replace '\s+', ' ') }
        Log ($o.Trim() -replace '\s+', ' ')
    }
    pnputil /scan-devices 2>&1 | Out-Null
    $now = Wait-Driver 'windows' 10
    foreach ($c in $now) { Log "now: $($c.Name) ($($c.Id)) uses $($c.Service)" }
    if (-not $now.Count) {
        # (still plugged in in its smartphone / webcam USB mode: the drivers are clean now, the camera
        # setting is what is left)
        $other = @(Get-OtherCanon)
        if ($other.Count) { return @{ Reason = 'other-mode'; Message = "$($other[0].Name) ($($other[0].Device)); its functions: $($other[0].Functions)" } }
        return @{ Reason = 'no-camera'; Message = $fail }
    }
    if (@($now | Where-Object { $_.Driver -in @('winusb', 'other') }).Count) { return @{ Reason = 'failed'; Message = $(if ($fail) { $fail } else { 'the camera is still not on Windows'' driver' }) } }
    return @{ Reason = 'restored' }
}

function Install-Task {
    $here = $PSScriptRoot
    foreach ($f in @('camera-driver.ps1', 'wdi-simple.exe', 'LICENSE-libwdi.txt')) {
        $src = Join-Path $here $f
        $dst = Join-Path $Base $f
        if ((Test-Path $src) -and ([IO.Path]::GetFullPath($src) -ne [IO.Path]::GetFullPath($dst))) {
            try { Copy-Item $src $dst -Force -ErrorAction Stop } catch { Log "could not copy $f to $Base`: $($_.Exception.Message)" }
        }
    }
    # SYSTEM and administrators own the folder; users may only read it, except the request folder
    # (Obscura writes what it wants there). Nobody but administrators can change what SYSTEM runs.
    # administrators own it too: a folder a user made beforehand stays theirs otherwise, and they could
    # swap in their own script for SYSTEM to run
    icacls $Base /setowner '*S-1-5-32-544' /T /C /Q 2>&1 | Out-Null
    icacls $Base /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' /T /C /Q 2>&1 | Out-Null
    icacls (Join-Path $Base 'request') /grant '*S-1-5-32-545:(OI)(CI)M' /T /C /Q 2>&1 | Out-Null

    $script = Join-Path $Base 'camera-driver.ps1'
    # the 64-bit PowerShell by its full path (the task runs as SYSTEM, 64-bit, but say it anyway)
    $ps = Join-Path $env:windir 'System32\WindowsPowerShell\v1.0\powershell.exe'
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
      <Command>$ps</Command>
      <Arguments>-NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File "$script"</Arguments>
    </Exec>
  </Actions>
</Task>
"@
    $err = ''
    if (Get-Command Register-ScheduledTask -ErrorAction SilentlyContinue) {
        try { Register-ScheduledTask -TaskName $Task -Xml $xml -Force -ErrorAction Stop | Out-Null } catch { $err = $_.Exception.Message }
    } else { $err = 'Register-ScheduledTask is not available' }
    if (-not (Test-Task)) {
        # the other way in: schtasks with the same task, from a UTF-16 file
        if ($err) { Log "Register-ScheduledTask: $err; trying schtasks" }
        $tmp = Join-Path $Base 'task.xml'
        try {
            [IO.File]::WriteAllText($tmp, $xml, [Text.Encoding]::Unicode)
            $o = schtasks /create /tn $Task /xml $tmp /f 2>&1 | Out-String
            if ($LASTEXITCODE -ne 0) { $err = "$err; schtasks: $($o.Trim())" }
        } catch { $err = "$err; $($_.Exception.Message)" }
        Remove-Item $tmp -Force -ErrorAction SilentlyContinue
    }
    if (Test-Task) {
        Log "task '$Task' registered (script version $Version)"
        # only now: the installer sets this up again until it worked
        Set-Content -Path (Join-Path $Base 'version.txt') -Value $Version -Encoding ASCII
        return @{ Ok = $true }
    }
    Log "could not register the task: $err"
    return @{ Ok = $false; Error = $err }
}

function Status {
    $cams = @(Get-Cameras)
    $other = @(Get-OtherCanon)
    $vf = Join-Path $Base 'version.txt'
    $mf = Join-Path $Base 'request\mode.txt'
    $log = @()
    if (Test-Path $LogFile) { $log = @(Get-Content $LogFile -Tail 40 -ErrorAction SilentlyContinue) }
    [ordered]@{
        script = $Version
        installed = (Test-Path (Join-Path $Base 'camera-driver.ps1'))
        tool = (Test-Path (Join-Path $Base 'wdi-simple.exe'))
        version = $(if (Test-Path $vf) { ((Get-Content $vf -TotalCount 1) -as [string]).Trim() } else { '' })
        task = (Test-Task)
        keep = $(if (Test-Path $KeepFile) { ((Get-Content $KeepFile -TotalCount 1) -as [string]).Trim() } else { $null })
        mode = $(if (Test-Path $mf) { ((Get-Content $mf -TotalCount 1) -as [string]).Trim() } else { '' })
        cameras = @($cams | ForEach-Object { [ordered]@{ pid = $_.Pid; id = $_.Id; name = $_.Name; service = $_.Service; class = $_.Class; driver = $_.Driver; problem = $_.Problem; status = $_.Status; known = $_.Known } })
        other = @($other | ForEach-Object { [ordered]@{ pid = $_.Pid; id = $_.Device; name = $_.Name; class = $_.Class; service = $_.Service; noStill = $_.NoStill; functions = $_.Functions } })
        hvci = (Get-Hvci)
        admin = (Is-Admin)
        log = $log
    }
}

function Write-Result($r) {
    if (-not $RunId) { return }
    $r['runId'] = $RunId
    $r['mode'] = $Mode
    $r['version'] = $Version
    $r['hvci'] = (Get-Hvci)
    $r['cameras'] = @(Get-Cameras | ForEach-Object { [ordered]@{ pid = $_.Pid; id = $_.Id; name = $_.Name; service = $_.Service; driver = $_.Driver; problem = $_.Problem } })
    $r['at'] = (Get-Date -Format 'yyyy-MM-dd HH:mm:ss')
    try { [IO.File]::WriteAllText((Join-Path $Base 'last-result.json'), ($r | ConvertTo-Json -Depth 5), (New-Object Text.UTF8Encoding($false))) } catch { Log "could not write last-result.json: $($_.Exception.Message)" }
}

if ($ReadOnly) {
    try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding($false) } catch {}
    Status | ConvertTo-Json -Depth 5 -Compress
    exit 0
}

Log "started (script version $Version, 64-bit: $([Environment]::Is64BitProcess), administrator: $(Is-Admin), user: $([Environment]::UserName))"
# one switch at a time (the task at logon, Obscura, an app's settings)
$mutex = $null
try {
    $mutex = New-Object System.Threading.Mutex($false, 'Global\ObscuraCameraDriver')
    try { $got = $mutex.WaitOne(150000) } catch [System.Threading.AbandonedMutexException] { $got = $true }
    if (-not $got) {
        Log 'another camera driver switch is still running'
        Write-Result ([ordered]@{ ok = $false; reason = 'busy'; message = 'another camera driver switch is still running' })
        exit 1
    }
} catch { $mutex = $null }

$exit = 0
switch ($Mode) {
    'setup' { $null = Install-Task; $null = Switch-ToWinUsb }
    'install' {
        $t = Install-Task
        if (Test-Path $KeepFile) { Log 'WinUSB asked for by hand: trying it again'; Remove-Item $KeepFile -Force -ErrorAction SilentlyContinue }
        Set-Content -Path (Join-Path $Base 'request\mode.txt') -Value 'winusb' -Encoding ASCII
        $s = Switch-ToWinUsb
        $ok = $s.Reason -in @('ok', 'already')
        if (-not $ok) { $exit = 1 }
        Write-Result ([ordered]@{ ok = $ok; reason = $s.Reason; code = $s.Code; raw = $s.Raw; message = $s.Message; problem = $s.Problem; task = $t.Ok; taskError = $t.Error })
    }
    'winusb' { $null = Switch-ToWinUsb }
    'restore' {
        if ($Keep) {
            # (not the "chosen in the Obscura settings" text: Obscura deletes that one when its settings want WinUSB)
            Set-Content -Path $KeepFile -Value "chosen by hand on $(Get-Date -Format 'yyyy-MM-dd HH:mm')" -Encoding ASCII
            Log 'keeping Windows'' driver from now on (until WinUSB is allowed again)'
        }
        $s = Restore-WindowsDriver
        $ok = $s.Reason -in @('restored', 'no-camera', 'other-mode')
        if (-not $ok) { $exit = 1 }
        Write-Result ([ordered]@{ ok = $ok; reason = $s.Reason; message = $s.Message; keep = [bool]$Keep })
    }
    'allow' {
        Remove-Item $KeepFile -Force -ErrorAction SilentlyContinue
        Set-Content -Path (Join-Path $Base 'request\mode.txt') -Value 'winusb' -Encoding ASCII
        Log 'WinUSB allowed again'
        $ok = -not (Test-Path $KeepFile)
        if (-not $ok) { $exit = 1 }
        Write-Result ([ordered]@{ ok = $ok; reason = $(if ($ok) { 'allowed' } else { 'failed' }) })
    }
    default { Log "unknown mode '$Mode'"; $exit = 2 }
}
# Obscura may have asked to go back to Windows' driver while this run was switching (the task
# ignores a start while it is still running, so that request would be lost, and the camera left
# on a driver Obscura can't use). (Not after a switch asked for by hand.)
$f = Join-Path $Base 'request\mode.txt'
if ($Mode -in @('setup', 'winusb') -and (Test-Path $f) -and (((Get-Content $f -TotalCount 1) -as [string]).Trim().ToLower() -eq 'restore')) {
    $Mode = 'restore'
    Log 'asked to go back to Windows'' driver meanwhile'
    $null = Restore-WindowsDriver
}
# the next run (at logon, or started by Obscura) switches to WinUSB again unless asked otherwise
if ($Mode -eq 'restore') { Set-Content -Path $f -Value 'winusb' -Encoding ASCII }
if ($mutex) { try { $mutex.ReleaseMutex() } catch {} }
exit $exit
