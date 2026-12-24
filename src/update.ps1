# Embedded by updater.rs and run once, only when a newer release exists.
$ErrorActionPreference = 'Stop'
$parent = [Diagnostics.Process]::GetProcessById([int]$env:FROSTWIN_PARENT)
$exe = $parent.MainModule.FileName
$dir = [IO.Path]::GetDirectoryName($exe)
$version = $env:FROSTWIN_VERSION
if ($version -cnotmatch '^[0-9]+\.[0-9]+\.[0-9]+$') { throw 'Invalid version' }

# A portable copy can coexist with an installation, even under the same account.
$key = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{6D3C7B2A-8F4E-4B1D-9A2C-3F5E7D8C9B0A}_is1'
$scope = $null
foreach ($hive in 'HKEY_CURRENT_USER', 'HKEY_LOCAL_MACHINE') {
    $location = [Microsoft.Win32.Registry]::GetValue($hive + '\' + $key, 'InstallLocation', $null)
    if ($location -and [IO.Path]::Combine($location, 'frostwin.exe') -eq $exe) {
        $scope = if ($hive -eq 'HKEY_CURRENT_USER') { '/CURRENTUSER' } else { '/ALLUSERS' }
        break
    }
}

# Stage portable replacements on the destination volume for File.Replace.
$base = if ($scope) { [IO.Path]::GetTempPath() } else { $dir }
$work = [IO.Path]::Combine($base, 'FrostWin-' + [guid]::NewGuid().ToString('N'))
$suffix = if ($scope) { 'setup.exe' } else { 'portable.zip' }
$name = 'frostwin-' + $version + '-x64-' + $suffix
$package = [IO.Path]::Combine($work, $name)
$staged = [IO.Path]::Combine($work, 'frostwin.exe')
$backup = [IO.Path]::Combine($work, 'previous.exe')
$release = 'https://github.com/hypeoman/frostwin/releases/download/v' + $version + '/'
$curl = [IO.Path]::Combine([Environment]::SystemDirectory, 'curl.exe')
$options = '-q', '--proto', '=https', '-fsSL', '--connect-timeout', '15', '--max-time', '120'

function Start-FrostWinProcess($file, $arguments) {
    $start = [Diagnostics.ProcessStartInfo]::new($file, $arguments)
    $start.UseShellExecute = $false
    $start.WorkingDirectory = [IO.Path]::GetDirectoryName($file)
    $start.EnvironmentVariables.Remove('FROSTWIN_PARENT')
    $start.EnvironmentVariables.Remove('FROSTWIN_VERSION')
    return [Diagnostics.Process]::Start($start)
}

$null = [IO.Directory]::CreateDirectory($work)
try {
    $sums = & $curl @options --max-filesize 65536 ($release + 'SHA256SUMS.txt')
    if ($LASTEXITCODE -ne 0) { throw 'Missing release checksums' }
    & $curl @options --max-filesize 67108864 -o $package ($release + $name)
    if ($LASTEXITCODE -ne 0) { throw 'Download failed' }

    # Keep the verified file open read-only until it has been consumed.
    $stream = [IO.File]::OpenRead($package)
    $sha = [Security.Cryptography.SHA256]::Create()
    $hash = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '')
    if ($sums -notcontains ($hash + '  ' + $name)) { throw 'Checksum mismatch' }

    if (!$scope) {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $zip = [IO.Compression.ZipFile]::OpenRead($package)
        try {
            $entry = $zip.GetEntry('frostwin.exe')
            if (!$entry -or !$entry.Length -or $entry.Length -gt 64MB) { throw 'Invalid executable' }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $staged)
        } finally {
            $zip.Dispose()
        }
    }

    # The UI authorizes the handoff only if this check is still wanted.
    [Console]::WriteLine('ready')
    if ([Console]::ReadLine() -ne 'install') { return }
    if (!$parent.WaitForExit(30000)) { return }

    $replaced = $false
    try {
        if ($scope) {
            $flags = '/SP- /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /NOCLOSEAPPLICATIONS /NORESTARTAPPLICATIONS /FROSTWINUPDATE=1 '
            $setup = Start-FrostWinProcess $package ($flags + $scope + ' /DIR="' + $dir + '"')
            $setup.WaitForExit()
            if ($setup.ExitCode -ne 0) { throw 'Setup failed' }
        } else {
            [IO.File]::Replace($staged, $exe, $backup)
            $replaced = $true
        }
        $null = Start-FrostWinProcess $exe '--updated'
    } catch {
        # Windows PowerShell converts a null backup path to an invalid empty string.
        if ($replaced) { [IO.File]::Replace($backup, $exe, $staged) }
        if (![IO.File]::Exists($exe) -and [IO.File]::Exists($backup)) {
            [IO.File]::Move($backup, $exe)
        }
        $null = Start-FrostWinProcess $exe '--update-failed'
    }
    [IO.File]::Delete($backup)
} finally {
    if ($sha) { $sha.Dispose() }
    if ($stream) { $stream.Dispose() }
    [IO.File]::Delete($package)
    [IO.File]::Delete($staged)
    if (![IO.File]::Exists($backup)) { [IO.Directory]::Delete($work) }
}
