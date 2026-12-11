# What the installer's tests ask NGen about the settings app and the APK Installer: whether each
# executable has a native image, and for which version of it. Dot-source it in a step.
#
#   . .github/scripts/installer/native-images.ps1
#   Assert-NativeImage "$env:PROGRAM_DIR\settings\DsaSettings.exe"

# The .NET Framework's NGen for this machine's processor: the ARM64 framework's on ARM64
# Windows (it comes with .NET Framework 4.8.1), the 64-bit one elsewhere.
function Get-NgenPath {
    $native = (Get-CimInstance Win32_Processor | Select-Object -First 1).Architecture
    # Win32_Processor.Architecture: 9 is x64, 12 is ARM64.
    $folder = if ($native -eq 12) { 'FrameworkArm64' } else { 'Framework64' }
    $ngen = Join-Path $env:WINDIR "Microsoft.NET\$folder\v4.0.30319\ngen.exe"
    if (-not (Test-Path $ngen)) { throw "there is no NGen at $ngen" }
    $ngen
}

# What NGen says about the assembly named $Name, and whether it knows one.
function Get-NativeImage([string]$Name) {
    $ngen = Get-NgenPath
    $text = & $ngen display $Name /nologo 2>&1 | Out-String
    $known = $LASTEXITCODE -eq 0 -and $text -match "(?m)^\s*$([regex]::Escape($Name)), Version="
    # NGen fails for an assembly it does not know. That is an answer, and a step ends with the
    # last program's exit code.
    $global:LASTEXITCODE = 0
    [pscustomobject]@{ Known = $known; Text = $text }
}

# The executable at $Exe has a native image of its own version, the one installed now.
function Assert-NativeImage([string]$Exe) {
    $assembly = [System.Reflection.AssemblyName]::GetAssemblyName($Exe)
    $image = Get-NativeImage $assembly.Name
    Write-Host "ngen display $($assembly.Name):"
    Write-Host $image.Text
    if (-not $image.Known) { throw "$($assembly.Name) has no native image" }
    $line = "$($assembly.Name), Version=$($assembly.Version),"
    if (-not $image.Text.Contains($line)) {
        throw "the native image of $($assembly.Name) is not of the installed version $($assembly.Version)"
    }
}
