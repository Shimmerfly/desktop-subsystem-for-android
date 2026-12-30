# Compile-only check for background agents on the owner's Windows machine.
#
# Runs `cargo check`, `cargo clippy` or `dotnet build` on four cores at the Idle priority class,
# and at most two at a time across every worktree, so the owner's own work keeps the rest of the
# machine. The script exits with the tool's own exit code, so it is 0 only when the check passed.
# Nothing else that builds or tests may run on this machine (AGENTS.md, Background agents).
#
#   pwsh scripts/compile-check.ps1 cargo-check  subsystems/dsa/host/core/Cargo.toml
#   pwsh scripts/compile-check.ps1 cargo-clippy subsystems/dsa/host/core/Cargo.toml -Extra '--all-targets','--','-D','warnings'
#   pwsh scripts/compile-check.ps1 dotnet-build subsystems/dsa/host/platform/windows/settings/DsaSettings.sln
#
# `kernel-c` compiles the kernel's C and assembly files that a worktree changed against
# upstream/develop (dsx/kernel/linux/), or with -All every file of arch/hosted, in the build
# environment scripts/kernel-toolchain.ps1 makes (a WSL distribution of its own). A changed header
# compiles every file of the architecture and the kernel's files that use its headers most. The
# path is the worktree, the current one when it is left out. The kernel is built for the host's
# own processor or for a browser, so each file is compiled for x86_64, for arm64 and for wasm, those
# of one alone (named *_x86_64, *_arm64 or *_wasm) for that one. `tests` is the core's own test kernel,
# x86_64 with fewer options, where the kernel's structures have other sizes. -Arch picks one of the four.
#
#   pwsh scripts/compile-check.ps1 kernel-c
#   pwsh scripts/compile-check.ps1 kernel-c .claude/worktrees/k1 -All
#   pwsh scripts/compile-check.ps1 kernel-c .claude/worktrees/k1 -Arch arm64
param(
    [Parameter(Mandatory, Position = 0)]
    [ValidateSet('cargo-check', 'cargo-clippy', 'dotnet-build', 'kernel-c')]
    [string]$Kind,
    [Parameter(Position = 1)]
    [string]$Path,
    [string[]]$Extra = @(),
    [switch]$All,
    [ValidateSet('all', 'x86_64', 'tests', 'arm64', 'wasm')]
    [string]$Arch = 'all'
)
$ErrorActionPreference = 'Stop'

if ($Kind -eq 'kernel-c' -and -not $Path) { $Path = (Get-Location).Path }
if (-not $Path) { throw "$Kind needs the manifest or project to check" }
if (-not (Test-Path -LiteralPath $Path)) { throw "no such manifest, project or worktree: $Path" }
$target = (Resolve-Path -LiteralPath $Path).Path

# Two places for all worktrees, of the other repository too, which uses this script as well: their locks
# live in the .scratch of the main checkout that this script is of, found through git's common directory,
# which every worktree shares. The kernel's kind has only the first place: both repositories have the one WSL
# distribution, in which a check replaces the files of the one before and which it stops when it ends. The
# other kinds take the second place first, so the first stays free for the kernel's.
$at = if (Test-Path -LiteralPath $target -PathType Container) { $target } else { Split-Path $target }
$common = (git -C $PSScriptRoot rev-parse --path-format=absolute --git-common-dir).Trim()
$scratch = Join-Path (Split-Path $common) '.scratch'
New-Item -ItemType Directory -Force -Path $scratch | Out-Null
$locks = @(Join-Path $scratch 'compile-check.lock')
if ($Kind -ne 'kernel-c') { $locks = @(Join-Path $scratch 'compile-check-2.lock') + $locks }

# Those that wait take turns in the order they came: Windows hands a mutex to the one that has
# waited longest, at once. The file below alone gave it to whoever looked first after it was let
# go, so a check could wait an hour while later ones went by. It stays for checks started from a
# checkout that has no turns yet. A check that was stopped leaves its turn to the next one.
$turns = [System.Threading.WaitHandle[]]@($locks | ForEach-Object {
        [System.Threading.Mutex]::new($false, 'Local\dsa-compile-check-' + ($_.ToLowerInvariant() -replace '[^a-z0-9]', '-'))
    })
try {
    $place = [System.Threading.WaitHandle]::WaitAny($turns, 0)
    if ($place -eq [System.Threading.WaitHandle]::WaitTimeout) {
        Write-Host 'Other compile checks are running; waiting for a turn.'
        $place = [System.Threading.WaitHandle]::WaitAny($turns)
    }
} catch {
    # The one before was stopped: the turn is this check's now.
    $stopped = $_.Exception
    while ($stopped -and $stopped -isnot [System.Threading.AbandonedMutexException]) { $stopped = $stopped.InnerException }
    if (-not $stopped) { throw }
    $place = $stopped.MutexIndex
}
$lockPath = $locks[$place]

$lock = $null
$waited = $false
while (-not $lock) {
    try {
        $lock = [System.IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None')
    } catch [System.IO.IOException] {
        if (-not $waited) { Write-Host 'Another compile check is running; waiting for it.'; $waited = $true }
        Start-Sleep -Seconds 5
    }
}

try {
    if ($Kind -eq 'kernel-c') {
        # The compiler runs in the WSL distribution, where `nice -n 19` and four jobs keep it
        # behind the owner's work; this script is Idle like the other kinds.
        [System.Diagnostics.Process]::GetCurrentProcess().PriorityClass = 'Idle'
        $distro = 'dsx-kernel-build'
        # wsl.exe writes its own messages in UTF-16 unless told otherwise.
        $env:WSL_UTF8 = '1'
        $names = wsl.exe --list --quiet 2>$null
        if (-not ($names | Where-Object { $_.Trim() -eq $distro })) {
            Write-Host "The kernel's build environment is not set up (no WSL distribution $distro)."
            Write-Host 'Set it up once with: pwsh scripts/kernel-toolchain.ps1'
            exit 3
        }

        $worktree = (git -C $at rev-parse --show-toplevel).Trim()
        $wslPath = { param($p) $f = [System.IO.Path]::GetFullPath($p); '/mnt/' + $f.Substring(0, 1).ToLowerInvariant() + ($f.Substring(2) -replace '\\', '/') }
        $arguments = @('check', (& $wslPath $worktree), '--arch', $Arch)
        # The other repository with the core has no options of DSA's. Its files are compiled with those of the
        # checkout that this script is in, so the build environment is not configured anew at each turn.
        if (-not (Test-Path -LiteralPath (Join-Path $worktree 'dsa/kernel/hosted.config'))) {
            $arguments += @('--options', (& $wslPath (Join-Path $PSScriptRoot '../dsa/kernel/hosted.config')))
        }
        if ($All) {
            $arguments += '--all'
        } else {
            # What the worktree changed since it left upstream/develop, committed or not.
            $base = (git -C $worktree merge-base upstream/develop HEAD).Trim()
            $changed = @(git -C $worktree diff --name-only $base -- dsx/kernel/linux) +
                @(git -C $worktree ls-files --others --exclude-standard -- dsx/kernel/linux)
            $files = $changed | Where-Object { $_ } | Sort-Object -Unique |
                ForEach-Object { $_.Substring('dsx/kernel/linux/'.Length) }
            if ($files) { Write-Host "changed kernel files: $($files -join ', ')" }
            $arguments += $files
        }

        # The script goes in on standard input and runs from a file, so that nothing it starts
        # can read the rest of it. tr takes out the carriage returns Windows checks it out with,
        # and the one PowerShell ends its input with.
        $script = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'kernel-toolchain.sh')
        try {
            $script | wsl.exe -d $distro -u root -e sh -c 'tr -d "\r" > /root/kernel-toolchain.sh && exec bash /root/kernel-toolchain.sh "$@" < /dev/null' sh @arguments
            $code = $LASTEXITCODE
        } finally {
            # Nothing else uses the distribution while the lock is held, so it stops here and
            # WSL gives its memory back.
            wsl.exe --terminate $distro | Out-Null
        }
        if ($code -ne 0) { Write-Host "the kernel's compile check failed with code $code." }
        exit $code
    }

    $quoted =($Extra | ForEach-Object { if ($_ -match '\s') { "`"$_`"" } else { $_ } }) -join ' '
    switch ($Kind) {
        'cargo-check'  { $tool = 'cargo'; $arguments = "check -j 4 --manifest-path `"$target`" $quoted" }
        'cargo-clippy' { $tool = 'cargo'; $arguments = "clippy -j 4 --manifest-path `"$target`" $quoted" }
        # No compiler server and no MSBuild node may outlive the build: a lingering
        # VBCSCompiler.exe or MSBuild node keeps running after the check, outside its four
        # cores, and serves the next build at whatever priority it was started with.
        'dotnet-build' {
            $tool = 'dotnet'
            $arguments = "build `"$target`" -m:4 -nologo -p:UseSharedCompilation=false -nodeReuse:false $quoted"
        }
    }
    $env:MSBUILDDISABLENODEREUSE = '1'
    $executable = (Get-Command $tool -CommandType Application | Select-Object -First 1).Source

    # The Idle priority class goes on this script first. A process started without a priority
    # flag inherits Idle from its parent, so the tool and every compiler it starts are Idle
    # from their first instruction, and anything the owner runs is scheduled first.
    # The tool is started directly rather than through `cmd /c start`, because `start` does not
    # hand the tool's exit code back, and a failed check would then report success.
    [System.Diagnostics.Process]::GetCurrentProcess().PriorityClass = 'Idle'
    $process = Start-Process -FilePath $executable -ArgumentList $arguments -NoNewWindow -PassThru
    # Reading the handle now keeps it open, so the exit code is still readable after the exit.
    $null = $process.Handle
    try { $process.PriorityClass = 'Idle' } catch { }
    # Only the tool itself is waited for. A wait on the whole process tree never returns while
    # the build leaves a descendant behind (a compiler server, VCTIP.EXE), and the lock would
    # then be held forever, queueing every other worktree's check behind it.
    $process.WaitForExit()
    $code = $process.ExitCode
    if ($null -eq $code) {
        Write-Host "$tool reported no exit code; the check counts as failed."
        $code = 1
    } elseif ($code -ne 0) {
        Write-Host "$tool exited with code $code; the check failed."
    }
    exit $code
} finally {
    $lock.Dispose()
    # The turn goes back here and not when the process ends: a script that runs several checks one
    # after another would keep a place it does not use while it waits for the next.
    $turns[$place].ReleaseMutex()
    $turns | ForEach-Object { $_.Dispose() }
}
