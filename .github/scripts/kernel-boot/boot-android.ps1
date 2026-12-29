# boot-android.ps1: boots an Android image on the kernel process through the service, as an
# installed DSA does, and checks that the image and the kernel agree. The Image test's
# kernel-boot job runs it on a Windows runner, elevated.
#
#   boot-android.ps1 -Kernel <vmlinux> -KernelProgram <dsa-kernel.exe>
#                    -Programs <folder of dsa-hostd.exe, dsa.exe, dsa-wm.exe, dsa-gfx.exe>
#                    -Image <image folder> -Work <empty folder> [-Package <app>]
#                    -Addon <folder of an ARM translation package> -App <an app's APK>
#                    -CrashProbe <folder of dsa-crash-probe and tombstone.sh>
#                    [-StartTimeout <seconds>]
#
# The service (dsa-hostd, registered as DsaHost and run as SYSTEM, as the installer registers it)
# boots the image's system disk from its own uncompressed copy, which it makes in the machine's
# kernel-disks folder, and a new user's disk. The window manager runs in this session, as the
# runner's user, with the Vulkan driver the job registered. The script waits for Android to be
# Active (boot completed and the agent connected) and for an app's window to present its first
# frame: the CLI waits on the service's events, and the timeouts are the only bound. Then it
# reads the kernel's console log and Android's log for what the image needs of the kernel.
#
# In developer mode, which adb needs, it has Android trim its file systems (`sm fstrim`, what
# Android does by itself once a day) and checks that both ext4s of the user's disk were trimmed.
# A program as large as Android's largest process crashes then, and Android has to write its whole
# tombstone.
#
# Then the window is closed and the graphics renderer rests, as on a PC left alone for a minute or
# two, and the app's window opens again on the renderer that starts for it: Android's framework has
# to live through that.
#
# It also installs an add-on (an ARM translation package) and starts Android again: the user's
# add-on disk is then one of the kernel's disks, and Android mounts it and the image on it from
# their partitions.
#
# It says how many files ext4's journal had to have on the host's disk before its own (those that
# took the name of another file): in Android's first boot, for an app that is installed then, and in
# the second boot. That they can be read is checked, and what they are is printed.
#
# Everything the boot wrote is in <Work>\logs, which the job keeps when the boot fails.
param(
    [Parameter(Mandatory = $true)][string]$Kernel,
    [Parameter(Mandatory = $true)][string]$KernelProgram,
    [Parameter(Mandatory = $true)][string]$Programs,
    [Parameter(Mandatory = $true)][string]$Image,
    [Parameter(Mandatory = $true)][string]$Work,
    [Parameter(Mandatory = $true)][string]$Addon,
    [Parameter(Mandatory = $true)][string]$App,
    [Parameter(Mandatory = $true)][string]$CrashProbe,
    [string]$Package = 'com.android.settings',
    [int]$StartTimeout = 1200,
    # How long the renderer may take to rest once no window is open.
    [int]$RestTimeout = 600
)
$ErrorActionPreference = 'Stop'

foreach ($file in $Kernel, $KernelProgram, (Join-Path $Image 'system.vhdx'), (Join-Path $Image 'image.json'),
        (Join-Path $Addon 'arm-translation.json'), (Join-Path $Addon 'system.img'), $App,
        (Join-Path $CrashProbe 'dsa-crash-probe'), (Join-Path $CrashProbe 'tombstone.sh')) {
    if (-not (Test-Path -LiteralPath $file)) { throw "$file is missing" }
}
# The service starts dsa-process.exe beside the kernel program for each of Android's processes.
$hostProgram = Join-Path (Split-Path $KernelProgram) 'dsa-process.exe'
if (-not (Test-Path -LiteralPath $hostProgram)) { throw "$hostProgram, the program of Android's processes, is not beside the kernel program" }
$dsa = Join-Path $Programs 'dsa.exe'
$hostd = Join-Path $Programs 'dsa-hostd.exe'
$wm = Join-Path $Programs 'dsa-wm.exe'

$logs = Join-Path $Work 'logs'
New-Item -ItemType Directory -Force $Work, $logs, (Join-Path $Work 'data') | Out-Null
$configPath = Join-Path $Work 'dsa-hostd.json'
# The folder the configuration is in is the machine's DSA folder: its kernel-disks folder holds
# the copy of the system disk. The service's log and the kernel's console log are in logs.
[ordered]@{
    kernel              = $Kernel
    system_image        = (Join-Path $Image 'system.vhdx')
    data_dir            = (Join-Path $Work 'data')
    data_disk_size_gb   = 16
    log_file            = (Join-Path $logs 'dsa-hostd.log')
    # SYSTEM, signed-in users and administrators: the runner's user is the caller.
    pipe_sddl           = 'D:P(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;BA)'
    # The window manager is started below, in this session, with this job's environment.
    keep_window_manager = $false
    kernel_process      = @{ program = $KernelProgram }
} | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $configPath -Encoding utf8NoBOM
Get-Content -LiteralPath $configPath

# A plain function, so the CLI's own options (--wait) pass through $args as they are.
function Invoke-Dsa {
    Write-Host "dsa $($args -join ' ')"
    & $dsa @args
    if ($LASTEXITCODE -ne 0) { throw "dsa $($args -join ' ') ended with $LASTEXITCODE" }
}

$problems = [System.Collections.Generic.List[string]]::new()
$wmProcess = $null
$logcatProcess = $null

# Android's log as it comes, from before the boot: the service asks each boot's daemon for it
# as soon as the daemon connects, so a boot that never completes (a service that aborts and
# takes zygote with it) still leaves its crash records and tombstone backtraces here. It is
# read until Android has stopped.
function Start-Logcat([string]$Name) {
    $script:logcatProcess = Start-Process -FilePath $dsa -ArgumentList 'logcat', '-b', 'all' -PassThru -NoNewWindow `
        -RedirectStandardOutput (Join-Path $logs "$Name.txt") `
        -RedirectStandardError (Join-Path $logs "$Name-errors.txt")
}

# The files that ext4's journal waited for since /data was mounted, as the kernel says to adb's
# shell, or -1. A connection to an earlier boot is let go of first.
function Get-Ordered {
    & $adb disconnect $address 2>&1 | Out-Null
    & $adb connect $address 2>&1 | Write-Host
    $to = Join-Path $logs 'mountstats.txt'
    $read = Start-Process -FilePath $adb -PassThru -NoNewWindow -RedirectStandardOutput $to `
        -ArgumentList '-s', $address, 'wait-for-device', 'shell', 'cat', '/proc/self/mountstats'
    if (-not $read.WaitForExit(120000)) {
        Stop-Process -Id $read.Id -Force
    } elseif ((Get-Content -Raw -LiteralPath $to) -match ' mounted on /data with fstype \S+ .*\bordered (\d+)') {
        return [long]$Matches[1]
    }
    $problems.Add('the kernel did not say how many files of /data its journal waited for')
    return -1
}

# Stops Android, and then the log it has nothing more to send to.
function Stop-Android {
    & $dsa stop --wait 2>&1 | Write-Host
    if ($script:logcatProcess) {
        if ($script:logcatProcess.HasExited) {
            $problems.Add("dsa logcat ended before Android stopped, with $($script:logcatProcess.ExitCode): see the logcat-stream errors")
        } else {
            Stop-Process -Id $script:logcatProcess.Id -Force
        }
        $script:logcatProcess = $null
    }
}

# Writes down where the time went until now, as say_times in boot-android.sh does. This computer counts
# how long a process ran and not how long it was ready and had no processor.
Add-Type -Namespace Dsa -Name KernelTimes -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)] public struct Text { public ushort Length; public ushort Room; public IntPtr At; }
[StructLayout(LayoutKind.Sequential)] public struct Named {
    public int Length; public IntPtr Root; public IntPtr Name; public uint Attributes; public IntPtr Security; public IntPtr Quality;
}
[DllImport("ntdll.dll")] static extern int NtOpenEvent(out IntPtr handle, uint access, ref Named named);
[DllImport("kernel32.dll", SetLastError = true)] static extern bool SetEvent(IntPtr handle);
[DllImport("kernel32.dll", SetLastError = true)] static extern bool CloseHandle(IntPtr handle);
[DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr OpenProcess(uint access, bool inherit, int id);
[DllImport("advapi32.dll", SetLastError = true)] static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
[DllImport("kernelbase.dll", SetLastError = true, CharSet = CharSet.Unicode)]
static extern bool GetAppContainerNamedObjectPath(IntPtr token, IntPtr sid, uint room, System.Text.StringBuilder path, out uint length);

// Has the kernel's process say what it counted: sets the event it waits for, whose name is among those
// of its container. What did not work, or nothing.
public static string Ask(int id, int session) {
    const uint queryLimited = 0x1000, query = 8, modify = 2;
    IntPtr process = OpenProcess(queryLimited, false, id), token, handle;
    if (process == IntPtr.Zero) return "OpenProcess: " + Marshal.GetLastWin32Error();
    bool opened = OpenProcessToken(process, query, out token);
    int why = Marshal.GetLastWin32Error();
    CloseHandle(process);
    if (!opened) return "OpenProcessToken: " + why;
    var path = new System.Text.StringBuilder(512);
    uint length;
    bool said = GetAppContainerNamedObjectPath(token, IntPtr.Zero, (uint)path.Capacity, path, out length);
    why = Marshal.GetLastWin32Error();
    CloseHandle(token);
    if (!said) return "GetAppContainerNamedObjectPath: " + why;
    string name = "\\Sessions\\" + session + "\\" + path + "\\dsx-kernel-memory-" + id;
    var text = new Text { Length = (ushort)(name.Length * 2), Room = (ushort)(name.Length * 2), At = Marshal.StringToHGlobalUni(name) };
    var place = Marshal.AllocHGlobal(Marshal.SizeOf(text));
    Marshal.StructureToPtr(text, place, false);
    var named = new Named { Length = Marshal.SizeOf(typeof(Named)), Name = place };
    int status = NtOpenEvent(out handle, modify, ref named);
    Marshal.FreeHGlobal(place);
    Marshal.FreeHGlobal(text.At);
    if (status != 0) return "NtOpenEvent of " + name + ": " + status.ToString("x8");
    said = SetEvent(handle);
    why = Marshal.GetLastWin32Error();
    CloseHandle(handle);
    return said ? "" : "SetEvent: " + why;
}
'@
function Write-Times([string]$When, [switch]$Android) {
    try {
        $said = @("== $When")
        foreach ($name in 'dsa-kernel', 'dsa-process') {
            $all = @(Get-Process -Name $name -ErrorAction SilentlyContinue)
            $user = ($all | ForEach-Object { $_.UserProcessorTime.TotalMilliseconds } | Measure-Object -Sum).Sum
            $kernel = ($all | ForEach-Object { $_.PrivilegedProcessorTime.TotalMilliseconds } | Measure-Object -Sum).Sum
            $said += "$($all.Count) $name used $user ms of user time and $kernel ms of kernel time"
        }
        if ($Android) {
            $said += "Android's own count, in its /proc/stat and /proc/pressure/cpu:"
            $said += & $adb -s $address shell 'head -1 /proc/stat; cat /proc/pressure/cpu'
        }
        foreach ($one in @(Get-Process -Name 'dsa-kernel' -ErrorAction SilentlyContinue)) {
            $why = [Dsa.KernelTimes]::Ask($one.Id, $one.SessionId)
            if ($why) { $said += "the kernel's process $($one.Id) was not asked: $why" }
        }
        $said | Add-Content -LiteralPath (Join-Path $logs 'host-times.txt') -Encoding utf8NoBOM
    } catch {
        Write-Host "the times ($When) were not written down: $_"
    }
}

# fr37_each_app_runs_from_a_signed_program_of_its_own_name and
# fr37_nothing_of_an_app_stays_after_its_last_process, on Android itself: the processes that run
# from the app's own programs. Its window and its Android processes are children of one of them, or
# that one is the window's own child where the user opened the app first.
$appPrograms = Join-Path $Programs 'apps'
function Get-AppProcesses([string]$Of) {
    @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -like "$appPrograms\*\$Of\*" })
}
function Test-AppGroup([string]$When) {
    $all = Get-AppProcesses $Package
    foreach ($one in $all) {
        Write-Host "$When`: $($one.ProcessId) below $($one.ParentProcessId), $([math]::Round($one.PrivatePageCount / 1KB)) KiB: $($one.ExecutablePath)"
    }
    $parents = @($all | Where-Object { $_.ExecutablePath -like '*\group\*' })
    $guests = @($all | Where-Object { $_.ExecutablePath -like '*\process\*' })
    $windows = @($all | Where-Object { $_.ExecutablePath -notlike '*\group\*' -and $_.ExecutablePath -notlike '*\process\*' })
    if ($parents.Count -ne 1) {
        # The kernel's console and the window manager say why an app has no such process.
        $why = foreach ($log in @(Get-ChildItem -LiteralPath $logs -Filter 'android-*.log') + @(Get-Item -LiteralPath (Join-Path $env:LOCALAPPDATA 'DSA\logs\dsa-wm.log') -ErrorAction SilentlyContinue)) {
            Select-String -LiteralPath $log.FullName -SimpleMatch -Pattern "$Package is shown one process at a time", 'is no child of its app' -ErrorAction SilentlyContinue |
                ForEach-Object { "$($log.Name): $($_.Line)" }
        }
        $why | Select-Object -Unique -Last 4 | ForEach-Object { Write-Host "$When`: $_" }
        $problems.Add("$When`: $($parents.Count) processes group those of $Package, not one: $($why ? @($why)[-1] : 'no log says why')")
        return
    }
    if ($guests.Count -eq 0) { $problems.Add("$When`: no process of $Package runs from the app's own program") }
    if ($windows.Count -ne 1) { $problems.Add("$When`: $($windows.Count) processes show the windows of $Package, not one") }
    foreach ($one in $guests + $windows) {
        if ($one.ParentProcessId -ne $parents[0].ProcessId -and $parents[0].ParentProcessId -ne $one.ProcessId) {
            $problems.Add("$When`: the process $($one.ProcessId) of $Package is shown apart from the app's others")
        }
    }
}
function Test-NoAppProcess([string]$When) {
    foreach ($one in Get-AppProcesses '*') {
        $process = Get-Process -Id $one.ProcessId -ErrorAction SilentlyContinue
        if ($process -and -not $process.WaitForExit(30000)) {
            $problems.Add("$When`: $($one.ExecutablePath) still runs, 30 s after Android stopped")
        }
    }
}

# nfr4_services_started_beside_the_main_thread_are_all_there, as in boot-android.sh.
function Test-Services([string] $When) {
    # Git writes CRLF here, and Android's shell takes the CR for a part of each line.
    $look = Join-Path $Work 'services.sh'
    [IO.File]::WriteAllText($look, [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'services.sh')).Replace("`r`n", "`n"))
    & $adb -s $address wait-for-device push $look /data/local/tmp/services.sh
    if ($LASTEXITCODE -ne 0) {
        $problems.Add("the look at Android's services was not copied to Android after ${When}: adb push ended with $LASTEXITCODE")
        return
    }
    $said = @(& $adb -s $address shell sh /data/local/tmp/services.sh)
    $ended = $LASTEXITCODE
    $said | ForEach-Object { Write-Host $_ }
    if ($ended -ne 0) {
        $problems.Add("after ${When}: $(@($said | Where-Object { $_ -match 'is not there|does not answer' }) -join ', ') (adb shell ended with $ended)")
    }
}

try {
    New-Service -Name DsaHost -BinaryPathName "`"$hostd`" service `"$configPath`"" -StartupType Manual | Out-Null
    # The service reports Running once its local API listens.
    Start-Service -Name DsaHost
    $wmProcess = Start-Process -FilePath $wm -PassThru
    Start-Logcat 'logcat-stream'

    # adb makes its key the first time it runs. The service gives Android the key it finds when
    # Android starts, so the key is made before that.
    $adb = Join-Path $env:ANDROID_HOME 'platform-tools\adb.exe'
    & $adb start-server
    if ($LASTEXITCODE -ne 0) { throw "adb start-server ended with $LASTEXITCODE" }
    Invoke-Dsa settings set developer-mode on

    $started = Get-Date
    Invoke-Dsa start --wait --timeout $StartTimeout
    Write-Host "Android was Active $([int]((Get-Date) - $started).TotalSeconds) s after the start"
    Write-Times 'Android is Active'
    Invoke-Dsa status
    $address = '127.0.0.1:58526'
    $booted = Get-Ordered
    Write-Host "files of /data that ext4's journal waited for in Android's first boot: $booted"
    Invoke-Dsa install $App
    Write-Host "files of /data that ext4's journal waited for as an app was installed: $((Get-Ordered) - $booted)"
    Invoke-Dsa launch $Package --wait-first-frame
    Test-AppGroup 'after the first launch'
    # nfr9_androids_own_trim_reaches_both_disks: `sm fstrim` ends once vold has trimmed them all.
    $trim = Start-Process -FilePath $adb -ArgumentList '-s', $address, 'wait-for-device', 'shell', 'sm', 'fstrim' -PassThru -NoNewWindow
    if (-not $trim.WaitForExit(120000)) {
        Stop-Process -Id $trim.Id -Force
        $problems.Add('Android did not end the trim it was asked for within two minutes')
    } elseif ($trim.ExitCode -ne 0) {
        $problems.Add("adb shell sm fstrim ended with $($trim.ExitCode)")
    }
    Test-Services 'the first start'
    # nfr5_the_crash_of_a_process_with_many_threads_leaves_a_whole_tombstone, as in boot-android.sh.
    & $adb -s $address push (Join-Path $CrashProbe 'dsa-crash-probe') (Join-Path $CrashProbe 'tombstone.sh') /data/local/tmp/
    if ($LASTEXITCODE -ne 0) {
        $problems.Add("the program that crashes was not copied to Android: adb push ended with $LASTEXITCODE")
    } else {
        Write-Times 'before the crash' -Android
        $dump = Join-Path $logs 'crash-dump.txt'
        $crash = Start-Process -FilePath $adb -ArgumentList '-s', $address, 'shell', 'sh', '/data/local/tmp/tombstone.sh' `
            -PassThru -NoNewWindow -RedirectStandardOutput $dump
        $ended = $crash.WaitForExit(180000)
        if (-not $ended) { Stop-Process -Id $crash.Id -Force }
        Get-Content -LiteralPath $dump | ForEach-Object { Write-Host $_ }
        if (-not $ended) {
            $problems.Add('the look at the crash of a process with 161 threads did not end within three minutes')
        } elseif ($crash.ExitCode -ne 0) {
            $problems.Add("Android wrote no whole tombstone of a process with 161 threads in tombstoned's 10 seconds, or the look at it broke off (adb shell ended with $($crash.ExitCode))")
        }
        Write-Times 'after the crash' -Android
    }
    & $dsa logcat -d -b all > (Join-Path $logs 'logcat.txt')
    if ($LASTEXITCODE -ne 0) { $problems.Add("dsa logcat ended with $LASTEXITCODE") }

    # A window, closed, the renderer stops, a window. SurfaceFlinger learns that its renderer went
    # only when it next draws, and one that does not build its context again ends there, with
    # Android's framework and every app.
    $renderer = Get-Process -Name 'dsa-gfx' -ErrorAction Stop | Select-Object -First 1
    $null = $renderer.Handle
    # The app's windows are those of the program of its own name that shows them.
    $window = Get-AppProcesses $Package |
        ForEach-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue } |
        Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
    if (-not $window -or -not $window.CloseMainWindow()) { throw "no program of $Package below $appPrograms has a window to close" }
    $closed = Get-Date
    if (-not $renderer.WaitForExit($RestTimeout * 1000)) {
        throw "the renderer still runs $RestTimeout s after the last window closed"
    }
    Write-Host "the renderer rested $([int]((Get-Date) - $closed).TotalSeconds) s after the last window closed"
    Invoke-Dsa launch $Package --wait-first-frame
    & $dsa logcat -d -b all > (Join-Path $logs 'logcat-after-rest.txt')
    if ($LASTEXITCODE -ne 0) { $problems.Add("dsa logcat ended with $LASTEXITCODE after the rest") }

    # The add-on goes on the user's add-on disk, which the next start attaches.
    Invoke-Dsa arm-translation install $Addon
    Stop-Android
    Test-NoAppProcess 'after the first stop'
    Start-Logcat 'logcat-stream-addon'
    Invoke-Dsa start --wait --timeout $StartTimeout
    Write-Host "files of /data that ext4's journal waited for in Android's second boot: $(Get-Ordered)"
    Invoke-Dsa arm-translation status
    Invoke-Dsa launch $Package --wait-first-frame
    Test-AppGroup 'after the second launch'
    Test-Services 'the second start'
    Stop-Android
    Test-NoAppProcess 'after the second stop'
}
catch {
    $problems.Add("$_")
}
finally {
    Stop-Android
    Stop-Service -Name DsaHost -ErrorAction SilentlyContinue
    & sc.exe delete DsaHost | Out-Null
    if ($wmProcess -and -not $wmProcess.HasExited) { Stop-Process -Id $wmProcess.Id -Force }
}

# Android's framework started once in the first boot: it lived through the renderer's rest.
$firstBoot = Join-Path $logs 'logcat-stream.txt'
if (Test-Path -LiteralPath $firstBoot) {
    $starts = @(Select-String -LiteralPath $firstBoot -SimpleMatch -Pattern 'Entered the Android system server!')
    if ($starts.Count -ne 1) {
        $problems.Add("Android's framework started $($starts.Count) times in the first boot, not once")
    }
}

# What the image's mount table, init scripts and cgroups need of the kernel, read from what the
# boot printed. The kernel's console log carries first stage init's and init's own lines.
$console = Get-ChildItem -LiteralPath $logs -Filter 'android-*.log' | Select-Object -First 1
if (-not $console) {
    $problems.Add('the kernel wrote no console log')
} else {
    $text = Get-Content -Raw -LiteralPath $console.FullName
    $logcatPath = Join-Path $logs 'logcat.txt'
    $logcat = (@($logcatPath, (Join-Path $logs 'logcat-stream.txt'), (Join-Path $logs 'logcat-stream-addon.txt')) |
        Where-Object { Test-Path -LiteralPath $_ } |
        ForEach-Object { Get-Content -Raw -LiteralPath $_ }) -join "`n"
    # What each host's boot has to print, and must not (kernel-lines.tsv): the line and what its
    # absence, or its presence, means.
    $required = [ordered]@{}
    $forbidden = [ordered]@{}
    foreach ($entry in Get-Content -LiteralPath (Join-Path $PSScriptRoot 'kernel-lines.tsv')) {
        $kind, $line, $meaning = $entry -split "`t", 3
        if ($kind -eq 'required') { $required[$line] = $meaning } else { $forbidden[$line] = $meaning }
    }
    foreach ($line in $required.Keys) {
        if (-not $text.Contains($line)) { $problems.Add($required[$line]) }
    }
    foreach ($line in $forbidden.Keys) {
        foreach ($where in @(@{ name = $console.Name; text = $text }, @{ name = 'logcat'; text = $logcat })) {
            if ($where.text.Contains($line)) {
                $problems.Add("$($forbidden[$line]): $($where.name) says '$line'")
            }
        }
    }
    # After this line the kernel's process ends the process it names, and Android may go on.
    $still = @(Select-String -Path (Join-Path $logs 'android-*.log*') -SimpleMatch -Pattern 'hosted: a processor stands still:')
    foreach ($line in ($still | Select-Object -First 5)) {
        $problems.Add("a processor of the kernel stood still: $($line.Line)")
    }
    foreach ($disk in '/metadata', '/mnt/vendor/dsa-data') {
        if ($logcat -notmatch "Trimmed [1-9][0-9]* bytes on $([regex]::Escape($disk)) ") {
            $problems.Add("Android's trim gave back nothing of $disk, so what is free there keeps its room on the host's disk")
        }
    }
    # Android's APEXes are file systems in files of the image, whose pages are the host's already.
    # The kernel says which one it keeps a second copy of all the same, and why.
    $twice = @(Select-String -LiteralPath $console.FullName -SimpleMatch -Pattern 'is in memory twice')
    $twice | ForEach-Object { Write-Host $_.Line }
    foreach ($line in ($twice | Where-Object { $_.Line.Contains(', on erofs,') } | Select-Object -First 5)) {
        $problems.Add("a file of the image is in memory twice: $($line.Line)")
    }
    # The same of the files in an APEX that are compressed, or that no host's pages are used for.
    $kept = @(Select-String -LiteralPath $console.FullName -Pattern 'the kernel keeps a copy of what is read of .* of /\S+/apex/\S+:')
    foreach ($line in ($kept | Select-Object -First 5)) {
        $problems.Add("what is read of an APEX is in memory twice: $($line.Line)")
    }
    Select-String -LiteralPath $console.FullName -SimpleMatch -Pattern 'avb', 'verity', 'cpuset', 'bow', '/data' |
        Select-Object -First 80 | ForEach-Object { Write-Host $_.Line }
    # A service of Android's that ends in the boot is an error, and so is a call that fails for no reason,
    # which only a kernel made to say so tells (CONFIG_HOSTED_TEST_ANSWERS). Each on a line of its own, for
    # whoever reads the run: init names what ended, and the kernel which copies failed and what the programs
    # logged of it.
    Select-String -LiteralPath $console.FullName -SimpleMatch -Pattern 'hosted_answers:' |
        Select-Object -First 200 | ForEach-Object { Write-Host $_.Line }
    $failed = @(Select-String -LiteralPath $console.FullName -Pattern 'hosted_answers: .* bytes were not (read|written) at ')
    if ($failed.Count -gt 0) {
        $problems.Add("$($failed.Count) copies of memory that a program has failed; the first: $($failed[0].Line)")
    }
    $again = @(Select-String -LiteralPath $console.FullName -Pattern "init: Service '(netd|zygote|surfaceflinger|servicemanager)' \(pid \d+\) exited with status [1-9]")
    if ($again.Count -gt 0) {
        $problems.Add("a service that Android's start needs ended in it: $($again[0].Line)")
    }
    # The add-on disk's own partition and the one over the add-on's image are each a mount.
    $mounted = @(Select-String -Path (Join-Path $logs 'android-*.log*') -Pattern 'erofs:? \(device (addons\d+)\): mounted' |
        ForEach-Object { $_.Matches[0].Groups[1].Value } | Sort-Object -Unique)
    Write-Host "mounted from the add-on disk: $($mounted -join ', ')"
    if ($mounted.Count -ne 2) {
        $problems.Add("Android was started with an add-on, and the kernel mounted $($mounted.Count) partitions of the add-on disk, not the disk's own and the add-on's image")
    }
}

if ($problems.Count -gt 0) {
    foreach ($problem in $problems) { Write-Host "::error::$problem" }
    exit 1
}
Write-Host 'Android booted on the kernel process with its own mount table, verified, and opened a window, also after the renderer rested'
