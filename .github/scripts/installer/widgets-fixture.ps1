# A stand-in for dsa.exe for the pictures of the settings app's Widgets page. The installer
# test has no real Android image, so nothing in it offers a widget; this answers
# `dsa widgets list --by-app --json` with three apps of one widget each (one with an icon; one
# with neither an icon nor a preview, which shows the stand-in icon; one whose widget has a
# preview and asks to be set up) and one placed widget, answers `dsa widgets previews` for the
# widget it is asked about, answers `dsa widgets watch --json` with the placed widget and then
# waits, writes every command to calls.txt beside itself, and hands every other command to the
# real dsa.exe. Dot-source it, then:
#
#   $fake = New-WidgetsFixture "$env:RUNNER_TEMP\widgets" "$env:PROGRAM_DIR\dsa.exe"
#   $env:DSA_CLI = $fake

Add-Type -AssemblyName System.Drawing

# A PNG picture of a widget, `$Width` by `$Height` pixels, as base64.
function New-WidgetPreview([int]$Width, [int]$Height, [string]$Color, [string]$Text) {
    $bitmap = New-Object System.Drawing.Bitmap $Width, $Height
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $graphics.Clear([System.Drawing.Color]::Transparent)
    $brush = New-Object System.Drawing.SolidBrush ([System.Drawing.ColorTranslator]::FromHtml($Color))
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $r = 24
    $path.AddArc(0, 0, $r, $r, 180, 90)
    $path.AddArc($Width - $r - 1, 0, $r, $r, 270, 90)
    $path.AddArc($Width - $r - 1, $Height - $r - 1, $r, $r, 0, 90)
    $path.AddArc(0, $Height - $r - 1, $r, $r, 90, 90)
    $path.CloseFigure()
    $graphics.FillPath($brush, $path)
    $font = New-Object System.Drawing.Font 'Segoe UI', 28, ([System.Drawing.FontStyle]::Bold), ([System.Drawing.GraphicsUnit]::Pixel)
    $format = New-Object System.Drawing.StringFormat
    $format.Alignment = [System.Drawing.StringAlignment]::Center
    $format.LineAlignment = [System.Drawing.StringAlignment]::Center
    $graphics.DrawString($Text, $font, [System.Drawing.Brushes]::White, (New-Object System.Drawing.RectangleF 0, 0, $Width, $Height), $format)
    $stream = New-Object System.IO.MemoryStream
    $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
    $graphics.Dispose()
    $bitmap.Dispose()
    [Convert]::ToBase64String($stream.ToArray())
}

# Writes the stand-in to `$Dir` and returns the path of the command to run as dsa.
function New-WidgetsFixture([string]$Dir, [string]$RealDsa) {
    New-Item -ItemType Directory -Force $Dir | Out-Null
    $icon = New-WidgetPreview 96 96 '#2F6FDE' '10'
    $weather = New-WidgetPreview 160 160 '#E8833A' '21 C'
    $placed = [ordered]@{
        id = 3; provider = 'com.example.clock/.ClockWidget'; package = 'com.example.clock'
        label = 'Clock'; app = 'Clock'
        placement = [ordered]@{ x = 64; y = 64; width_dp = 180; height_dp = 110 }
    }
    # As dsa prints the gallery: each app with its icon and its widgets, whose previews it
    # leaves out, and the widgets placed.
    $list = [ordered]@{
        apps = @(
            [ordered]@{ package = 'com.example.clock'; app = 'Clock'; icon_png = $icon
                widgets = @([ordered]@{ provider = 'com.example.clock/.ClockWidget'; package = 'com.example.clock'; label = 'Clock face'
                        app = 'Clock'; preview_png = ''; default_width_dp = 180; default_height_dp = 110; needs_configuration = $false }) }
            [ordered]@{ package = 'com.example.notes'; app = 'Notes'; icon_png = ''
                widgets = @([ordered]@{ provider = 'com.example.notes/.NoteWidget'; package = 'com.example.notes'; label = 'Sticky note'
                        app = 'Notes'; preview_png = ''; default_width_dp = 250; default_height_dp = 250; needs_configuration = $false }) }
            [ordered]@{ package = 'com.example.weather'; app = 'Weather'; icon_png = ''
                widgets = @([ordered]@{ provider = 'com.example.weather/.Forecast'; package = 'com.example.weather'; label = 'Forecast'
                        app = 'Weather'; preview_png = ''; default_width_dp = 250; default_height_dp = 180; needs_configuration = $true }) }
        )
        widgets = @($placed)
    }
    $list | ConvertTo-Json -Depth 6 -Compress | Set-Content -Encoding ascii "$Dir\widgets.json"
    # Only the forecast has a preview; a widget without one is left out of dsa's answer.
    [ordered]@{ previews = @([ordered]@{ provider = 'com.example.weather/.Forecast'; source = 'image'; preview_png = $weather }) } |
        ConvertTo-Json -Depth 6 -Compress | Set-Content -Encoding ascii "$Dir\previews.json"
    [ordered]@{ previews = @() } | ConvertTo-Json -Compress | Set-Content -Encoding ascii "$Dir\no-previews.json"
    [ordered]@{ event = 'widgets'; widgets = @($placed) } | ConvertTo-Json -Depth 5 -Compress |
        Set-Content -Encoding ascii "$Dir\watch.json"
    Remove-Item "$Dir\calls.txt" -ErrorAction SilentlyContinue
    $cmd = @"
@echo off
echo %* >>"%~dp0calls.txt"
if "%~1 %~2"=="widgets list" (
  type "%~dp0widgets.json"
  exit /b 0
)
if "%~1 %~2"=="widgets previews" (
  echo %* | findstr /l /c:"com.example.weather/.Forecast" >nul
  if errorlevel 1 (type "%~dp0no-previews.json") else (type "%~dp0previews.json")
  exit /b 0
)
if "%~1 %~2"=="widgets watch" (
  type "%~dp0watch.json"
  ping -n 600 127.0.0.1 >nul
  exit /b 0
)
"$RealDsa" %*
"@
    Set-Content -Encoding ascii "$Dir\dsa.cmd" $cmd
    "$Dir\dsa.cmd"
}
