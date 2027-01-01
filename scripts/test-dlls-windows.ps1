# Checks that View takes Windows' DLLs from Windows' own folder, whatever is beside it. It opens the
# file browser, a picture, a sound and a 3D model from a folder of their own in the temp folder, once
# to see which DLLs View uses and once with a copy of each beside it, and lists any that were taken
# from there.
#
# It sees only what's loaded in those seconds: not what a right-click, a PDF or saving brings in.
#
# Each window opens for some seconds and is ended again, so run it on the desktop of a test PC.
#
#   pwsh scripts/test-dlls-windows.ps1                         # target\release\view.exe
#   pwsh scripts/test-dlls-windows.ps1 dist\View-1.10.0-Portable.exe

param([string]$Exe = (Join-Path $PSScriptRoot '..\target\release\view.exe'), [int]$Seconds = 8)

$ErrorActionPreference = 'Stop'
$source = (Resolve-Path $Exe).Path
$folder = Join-Path ([IO.Path]::GetTempPath()) "view-dll-test-$PID"
$files = "$folder-files"
$system = [Environment]::SystemDirectory
# Used now and then, so a short run may not show them.
$more = 'cryptbase', 'cryptsp', 'd3dcompiler_47', 'dnsapi', 'edputil', 'iertutil', 'iphlpapi', 'mfplat', 'mfreadwrite', 'msftedit', 'netutils', 'profapi', 'propsys', 'rsaenh', 'urlmon', 'userenv', 'uxtheme', 'version', 'winhttp', 'winmm', 'wldp'

New-Item -ItemType Directory $files | Out-Null
Set-Content (Join-Path $files 'model.stl') "solid a`nfacet normal 0 0 1`nouter loop`nvertex 0 0 0`nvertex 1 0 0`nvertex 0 1 0`nendloop`nendfacet`nendsolid a"
$opens = [ordered]@{
    Browser = @('--files', "`"$files`"")
    Picture = @("`"$env:SystemRoot\Web\Wallpaper\Windows\img0.jpg`"")
    Sound   = @("`"$env:SystemRoot\Media\Alarm01.wav`"")
    Model   = @("`"$(Join-Path $files 'model.stl')`"")
}

# Runs View with copies of `$names` beside it. Gives the paths of the DLLs it had loaded.
function Modules([string]$kind, [string[]]$names) {
    if (Test-Path $folder) { Remove-Item $folder -Recurse -Force }
    # The portable name keeps its settings beside it, away from this person's own.
    New-Item -ItemType Directory (Join-Path $folder 'View settings') | Out-Null
    Set-Content (Join-Path $folder 'View settings\settings.json') '{"check_updates":false}'
    $program = Join-Path $folder 'View-dll-test-Portable.exe'
    Copy-Item $source $program
    foreach ($name in $names) {
        $dll = Join-Path $system $name
        if (Test-Path $dll) { Copy-Item $dll $folder }
    }
    $process = Start-Process $program -ArgumentList $opens[$kind] -WorkingDirectory $system -PassThru
    $null = $process.Handle
    if ($process.WaitForExit($Seconds * 1000)) { throw ('{0} ended by itself with 0x{1:X}.' -f $kind, $process.ExitCode) }
    $process.Refresh()
    $paths = $process.Modules | ForEach-Object FileName
    $process.Kill()
    $null = $process.WaitForExit(5000)
    $paths
}

$fails = 0
try {
    foreach ($kind in $opens.Keys) {
        $used = Modules $kind @() | Where-Object { $_ -like '*.dll' } | Split-Path -Leaf
        $names = @($used) + @($more | ForEach-Object { "$_.dll" }) | Sort-Object -Unique
        $beside = @(Modules $kind $names | Where-Object { $_ -like "*\$(Split-Path $folder -Leaf)\*.dll" } | Split-Path -Leaf)
        if ($beside) { "  FAIL $kind took $($beside -join ', ') from its own folder"; $fails++ } else { "  ok   $kind took none of $($names.Count) from its own folder" }
    }
} finally {
    Start-Sleep 1
    Remove-Item $folder, $files -Recurse -Force -ErrorAction SilentlyContinue
}
if ($fails) { exit 1 }
