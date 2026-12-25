# Install a nabi toolchain into $env:NABI_HOME (default
# %USERPROFILE%\.nabi) on Windows: $NABI_HOME\toolchains\<version>-<triple>\,
# made the default, with the proxies $NABI_HOME\bin\{nabi,nabic,nabicc,nabils}.exe,
# and $NABI_HOME\bin put on the user's PATH. The counterpart of install.sh.
#
#   powershell -ExecutionPolicy Bypass -c "[Net.ServicePointManager]::SecurityProtocol = 'Tls12'; irm https://nabi.sh/install.ps1 | iex"
#   powershell -ExecutionPolicy Bypass -File install.ps1 -Archive nabi-<version>-<triple>.zip
#   nabi-<version>-<triple>\install.ps1          (from an unpacked archive)
#   powershell -ExecutionPolicy Bypass -File install.ps1 -Version 0.1.0   (that release)
#   powershell -ExecutionPolicy Bypass -File install.ps1 -NoPackages      (without the official packages)
#
# Environment: NABI_HOME, NABI_VERSION (default below), NABI_DIST (where
# releases are downloaded from), NABI_NO_MODIFY_PATH, NABI_NO_PACKAGES,
# NABI_NO_INDEX_MIRROR, NO_COLOR, CLICOLOR_FORCE. With NABI_DIST set to
# another server it is written to $NABI_HOME\config.nabion as `dist`, so
# `nabi toolchain update` keeps using it; for dist.nabi-lang.org it also
# writes $NABI_HOME\sources.nabion, the package index from its mirror,
# unless the file exists or -NoIndexMirror (or NABI_NO_INDEX_MIRROR=1)
# is given. Downloads go over HTTPS with TLS 1.2 or newer
# only: NABI_DIST must be an https:// URL (plain http only from a loopback
# host, a local test server). A download is checked against the release's
# SHA256SUMS; with minisign.exe on PATH, SHA256SUMS.minisig must verify
# with the release key first, else the end says how to check it by hand.
# -Key <file> (a minisign .pub file) replaces the release key, to test a
# set signed with a throwaway key; it warns, naming the key. A release carries the official packages, so
# builds that use them need no network; -NoPackages (or NABI_NO_PACKAGES=1)
# runs `nabi component remove packages` after the install. nabic links with its own linker and import libraries:
# no MSVC or Windows SDK.
#
# It puts $NABI_HOME\bin first on the user's PATH and writes the PowerShell
# completions to $NABI_HOME\completions\nabi.ps1, loaded from the profile.
# -NoModifyPath (or NABI_NO_MODIFY_PATH=1) leaves PATH and the profile
# alone and says what to add.
#
# Output is that of install.sh and `nabi toolchain update`: status words
# right-aligned, in the logo's pink, on a console or with CLICOLOR_FORCE,
# never with NO_COLOR or TERM=dumb. -Quiet prints errors only, -Verbose
# adds notes (URLs, paths). On a console the archive download shows a
# progress line (not with -Quiet or TERM=dumb).
#
# Everything runs from Main, called on the last line, so a download cut
# short runs nothing.
[Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSAvoidUsingWriteHost', '',
    Justification = 'Status lines for a person, colored on a console.')]
param([string]$Archive, [string]$Version, [string]$Key, [switch]$NoModifyPath, [switch]$NoPackages, [switch]$NoIndexMirror, [switch]$Quiet, [switch]$Verbose)
$ErrorActionPreference = 'Stop'
# Windows PowerShell 5.1 redraws a progress bar per chunk (a download many
# times slower) and may offer TLS 1.0 only: TLS 1.2 and nothing older.
# PowerShell 7 never offers less than 1.2.
$ProgressPreference = 'SilentlyContinue'
if ($PSVersionTable.PSEdition -ne 'Core') {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
}

if (-not $Version) { $Version = if ($env:NABI_VERSION) { $env:NABI_VERSION } else { '0.2.11' } }
# The release key, keys/release.pub (key id B33E6FE61BE5314C).
$releaseKey = 'RWRMMeUb5m8+s0rEtzbR47dmyrMdlGyGQSvWUn/Ob5QYh0GHgs1GvJEs'
$dist = if ($env:NABI_DIST) { $env:NABI_DIST } else { 'https://github.com/nabi-lang/nabi/releases' }
$home_ = if ($env:NABI_HOME) { $env:NABI_HOME } else { Join-Path $env:USERPROFILE '.nabi' }
if ($env:NABI_NO_MODIFY_PATH -and $env:NABI_NO_MODIFY_PATH -ne '0') { $NoModifyPath = $true }
if ($env:NABI_NO_PACKAGES -and $env:NABI_NO_PACKAGES -ne '0') { $NoPackages = $true }
if ($env:NABI_NO_INDEX_MIRROR -and $env:NABI_NO_INDEX_MIRROR -ne '0') { $NoIndexMirror = $true }
# https, or plain http from a loopback host (a local test server); no
# quote or backslash, which config.nabion could not take as it is.
$distOk = $dist -match '^(https://.|http://(127\.0\.0\.1|localhost|\[::1\])([:/]|$))' -and $dist -notmatch '["\\]'
$forced = $env:CLICOLOR_FORCE -and $env:CLICOLOR_FORCE -ne '0'
$color = if ($env:NO_COLOR) { $false }
    elseif ($forced) { $true }
    elseif ($env:TERM -eq 'dumb') { $false }
    else { -not [Console]::IsOutputRedirected }
# Escapes where the console takes them (Windows Terminal, PowerShell 7),
# else conhost's own colours: Magenta, the nearest of its 16 to the pink.
$vt = $color -and ($forced -or $Host.UI.SupportsVirtualTerminal)
$fg = @{ Status = 'Magenta'; Error = 'Red'; Note = 'Magenta' }
$e = [char]27
# The logo's pink, #ec7fa9 (236,127,169); 211 (#ff87af) is the nearest
# xterm-256 colour. Windows Terminal takes 24-bit colour.
$sgr = if (-not $vt) { @{ Status = ''; Error = ''; Note = ''; Reset = '' } }
    elseif ($env:COLORTERM -in 'truecolor', '24bit' -or $env:WT_SESSION) {
        @{ Status = "${e}[1;38;2;236;127;169m"; Error = "${e}[1;38;2;255;95;95m"; Note = "${e}[38;2;236;127;169m"; Reset = "${e}[0m" }
    } elseif ($env:TERM -like '*256color*') {
        @{ Status = "${e}[1;38;5;211m"; Error = "${e}[1;38;5;203m"; Note = "${e}[38;5;211m"; Reset = "${e}[0m" }
    } else {
        @{ Status = "${e}[1;95m"; Error = "${e}[1;91m"; Note = "${e}[95m"; Reset = "${e}[0m" }
    }
$quiet_ = [bool]$Quiet
$verbose_ = [bool]$Verbose

# The hosts with a release archive (scripts/check/targets.sh checks it).
$supported = 'aarch64-apple-darwin', 'x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu', 'x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc', 'x86_64-unknown-linux-musl', 'aarch64-unknown-linux-musl', 'x86_64-unknown-freebsd'

# The archive and key are parameters: Main assigns the archive when it downloads one.
function Main([string]$Archive, [string]$Key) {
    # $Text in role $Role's colour, then $Rest, as one line.
    function Paint([string]$Role, [string]$Lead, [string]$Text, [string]$Rest) {
        if ($vt -or -not $color) {
            Write-Host ('{0}{1}{2}{3}{4}' -f $Lead, $sgr[$Role], $Text, $sgr.Reset, $Rest)
        } else {
            Write-Host -NoNewline $Lead
            Write-Host -NoNewline -ForegroundColor $fg[$Role] $Text
            Write-Host $Rest
        }
    }
    # A status line: $Word right-aligned, then $Text.
    function Status([string]$Word, [string]$Text) {
        if (-not $quiet_) { Paint 'Status' '' ('{0,12}' -f $Word) " $Text" }
    }
    function Note([string]$Text) {
        if ($verbose_) { Paint 'Note' '' ('{0,12}:' -f 'note') " $Text" }
    }
    function Info([string]$Text) { if (-not $quiet_) { Write-Host $Text } }
    function Err([string]$Text) { Paint 'Error' 'install.ps1: ' 'error:' " $Text" }

    # The machine's architecture, not this PowerShell's: an x64 or x86
    # PowerShell on arm64 Windows runs emulated and sees its own.
    function HostTriple {
        $env_ = Get-ItemProperty -ErrorAction SilentlyContinue 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
        $arch = if ($env_ -and $env_.PROCESSOR_ARCHITECTURE) { $env_.PROCESSOR_ARCHITECTURE } else { $env:PROCESSOR_ARCHITECTURE }
        switch ($arch) {
            'AMD64' { 'x86_64-pc-windows-msvc' }
            'ARM64' { 'aarch64-pc-windows-msvc' }
            default { throw "no nabi toolchain for the $arch architecture; build nabi from source: https://github.com/nabi-lang/nabi#building-from-source" }
        }
    }


    # Download $Uri to $OutFile: $false on a 404, an error on anything else.
    function Download([string]$Uri, [string]$OutFile) {
        try {
            Invoke-WebRequest -UseBasicParsing -Uri $Uri -OutFile $OutFile
            return $true
        } catch {
            $r = $_.Exception.Response
            if ($r -and [int]$r.StatusCode -eq 404) { return $false }
            if ($r) { throw "cannot download ${Uri}: HTTP $([int]$r.StatusCode)" }
            throw "cannot download $Uri (no network, or the host is unreachable?): $($_.Exception.Message)"
        }
    }

    # Whether a progress line can be drawn: a console, not -Quiet.
    $shown = -not $quiet_ -and $env:TERM -ne 'dumb' -and -not [Console]::IsOutputRedirected
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $units = 'B', 'KiB', 'MiB', 'GiB'
    function Columns { try { [Console]::WindowWidth } catch { 80 } }
    # The unit $N bytes read best in, 1024 and up.
    function Unit([double]$N) {
        $i = 0
        while ($N -ge 1024 -and $i -lt 3) { $N /= 1024; $i++ }
        $i
    }
    # $N bytes in unit $U: 12.3 MiB.
    function Size([double]$N, [int]$U) {
        if ($U -eq 0) { return "$([long]$N) B" }
        '{0} {1}' -f ($N / [math]::Pow(1024, $U)).ToString('0.0', $inv), $units[$U]
    }
    # The progress line: a bar under the status text, 12.3/45.6 MiB, the
    # rate; narrower than the console, so it never wraps.
    function BarLine([long]$Got, [long]$Total, [double]$Secs) {
        $room = (Columns) - 1
        $count = if ($Total -gt 0) {
            $u = Unit $Total
            if ($u -eq 0) { "$Got/$Total B" }
            else { '{0}/{1} {2}' -f (Size $Got $u).Split(' ')[0], (Size $Total $u).Split(' ')[0], $units[$u] }
        } else { Size $Got (Unit $Got) }
        $tail = if ($Secs -ge 0.5) { "$count  $(Size ($Got / $Secs) (Unit ($Got / $Secs)))/s" } else { $count }
        $inner = [math]::Min(30, $room - 13 - 3 - $tail.Length)
        if ($Total -le 0 -or $inner -lt 10) { return (' ' * 13) + $tail }
        $done = [int][math]::Floor([math]::Min($Got, $Total) / $Total * $inner)
        $fill = if ($done -eq 0) { '' } elseif ($done -eq $inner) { '=' * $inner } else { ('=' * ($done - 1)) + '>' }
        '{0}[{1}{2}{3}{4}] {5}' -f (' ' * 13), $sgr.Status, $fill, $(if ($fill) { $sgr.Reset } else { '' }), (' ' * ($inner - $done)), $tail
    }
    # Download as Download does, with a progress line on a console: a
    # chunked copy, redrawn at most five times a second (the host's own
    # bar slows Windows PowerShell 5.1 down many times), then erased.
    function DownloadShown([string]$Uri, [string]$OutFile) {
        if (-not $shown) { return Download $Uri $OutFile }
        try {
            $resp = ([Net.WebRequest]::Create($Uri)).GetResponse()
        } catch {
            $x = $_.Exception
            while ($x.InnerException -and $x -isnot [Net.WebException]) { $x = $x.InnerException }
            $r = if ($x -is [Net.WebException]) { $x.Response } else { $null }
            if ($r -and [int]$r.StatusCode -eq 404) { return $false }
            if ($r) { throw "cannot download ${Uri}: HTTP $([int]$r.StatusCode)" }
            throw "cannot download $Uri (no network, or the host is unreachable?): $($x.Message)"
        }
        try {
            $in = $resp.GetResponseStream()
            $out = [IO.File]::Create($OutFile)
            $buf = New-Object byte[] 65536
            $got = [long]0
            $clock = [Diagnostics.Stopwatch]::StartNew()
            $last = [long]-1000
            while (($n = $in.Read($buf, 0, $buf.Length)) -gt 0) {
                $out.Write($buf, 0, $n)
                $got += $n
                if ($clock.ElapsedMilliseconds - $last -ge 200) {
                    $last = $clock.ElapsedMilliseconds
                    [Console]::Write("`r" + (BarLine $got $resp.ContentLength $clock.Elapsed.TotalSeconds))
                }
            }
        } catch {
            throw "cannot download $Uri (the connection broke?): $($_.Exception.Message)"
        } finally {
            if ($out) { $out.Dispose() }
            if ($in) { $in.Dispose() }
            $resp.Close()
            [Console]::Write("`r" + (' ' * ((Columns) - 1)) + "`r")
        }
        return $true
    }

    try {
        $tmp = Join-Path ([IO.Path]::GetTempPath()) "nabi-install-$([Guid]::NewGuid())"
        New-Item -ItemType Directory $tmp | Out-Null
        try {
            # A NABI_DIST is kept in config.nabion, so it is checked for -Archive too.
            if ($env:NABI_DIST -and -not $distOk) {
                throw "NABI_DIST must be an https:// URL, not $dist; set NABI_DIST=https://<host>/<path> (or remove it for the GitHub releases), or download the archive yourself and run: install.ps1 -Archive <file>"
            }
            # An unpacked toolchain around this script installs itself.
            $here = if ($PSScriptRoot) { $PSScriptRoot } else { '' }
            if (-not $Archive -and $here -and (Test-Path "$here\bin\nabi.exe") -and (Test-Path "$here\bin\nabic.exe")) {
                $src = $here
            } else {
                if (-not $Archive) {
                    if (-not $distOk) {
                        throw "NABI_DIST must be an https:// URL, not $dist; set NABI_DIST=https://<host>/<path> (or remove it for the GitHub releases), or download the archive yourself and run: install.ps1 -Archive <file>"
                    }
                    $triple = HostTriple
                    if ($Version -notmatch '^\d+\.\d+\.\d+') {
                        throw "-Version takes a full version like 0.1.0, not $Version"
                    }
                    $url ="$dist/download/v$Version/nabi-$Version-$triple.zip"
                    Status 'Downloading' "nabi $Version ($triple)"
                    Note "from $url"
                    $Archive = Join-Path $tmp 'nabi.zip'
                    if (-not (DownloadShown $url $Archive)) {
                        # No such host, or no such version.
                        if ($supported -contains $triple) {
                            throw "nabi $Version has no release archive at $url; check the version (-Version, NABI_VERSION)"
                        }
                        throw ("there is no nabi $Version release archive for $triple`n" +
                            "  release archives are built for: $($supported -join ' ')`n" +
                            "  on this host, build nabi from source: see `"Building from source`" in`n" +
                            "  https://github.com/nabi-lang/nabi#building-from-source")
                    }
                    # The signed SHA256SUMS, checked with minisign when it is here.
                    $rel = "$dist/download/v$Version"
                    foreach ($f in 'SHA256SUMS', 'SHA256SUMS.minisig') {
                        if (-not (Download "$rel/$f" (Join-Path $tmp $f))) {
                            throw "$rel/$f is missing (HTTP 404), so the archive cannot be checked; report it at https://github.com/nabi-lang/nabi/issues"
                        }
                    }
                    $pub = $releaseKey
                    if ($Key) {
                        if (-not (Test-Path $Key)) { throw "-Key $Key does not exist; give a minisign public key file, or leave out -Key" }
                        $pub = (Get-Content $Key | Where-Object { $_.Trim() -and $_ -notmatch '^untrusted comment:' } | Select-Object -Last 1).Trim()
                        $raw = [Convert]::FromBase64String($pub)
                        $id = (($raw[9..2] | ForEach-Object { '{0:X2}' -f $_ }) -join '')
                        Paint 'Error' 'install.ps1: ' 'warning:' " trusting key $id from $Key instead of the nabi release key B33E6FE61BE5314C"
                    }
                    $signed = $false
                    if (Get-Command minisign -ErrorAction SilentlyContinue) {
                        & minisign -Vq -P $pub -m (Join-Path $tmp 'SHA256SUMS') -x (Join-Path $tmp 'SHA256SUMS.minisig') | Out-Null
                        if ($LASTEXITCODE) {
                            throw 'SHA256SUMS.minisig does not verify with the key: the download is damaged or was altered, so nothing was installed; try again, and report it at https://github.com/nabi-lang/nabi/security if it persists'
                        }
                        $signed = $true
                        Note "SHA256SUMS.minisig verifies with $(if ($Key) { $Key } else { 'the release key' })"
                    }
                    $name = "nabi-$Version-$triple.zip"
                    $line = Get-Content (Join-Path $tmp 'SHA256SUMS') | Where-Object { ($_ -split '\s+')[1] -in $name, "*$name" } | Select-Object -First 1
                    if (-not $line) { throw "the release's SHA256SUMS lists no $name, so it cannot be checked; report it at https://github.com/nabi-lang/nabi/issues" }
                    Set-Content -Path "$Archive.sha256" -Value "$(($line -split '\s+')[0])  $name"
                }
                if (-not (Test-Path $Archive)) { throw "$Archive does not exist; give the path of a nabi-<version>-<triple>.zip to -Archive" }
                # A download is checked against its release's .sha256, an archive
                # file against the one beside it, if any.
                if (Test-Path "$Archive.sha256") {
                    $want = ((Get-Content -Raw "$Archive.sha256").Trim() -split '\s+')[0].ToLower()
                    # .NET, not Get-FileHash or Expand-Archive: Windows PowerShell
                    # started from PowerShell 7 inherits its PSModulePath and
                    # cannot load either.
                    $sha = [Security.Cryptography.SHA256]::Create()
                    $fs = [IO.File]::OpenRead((Resolve-Path $Archive).Path)
                    try { $got = -join ($sha.ComputeHash($fs) | ForEach-Object { $_.ToString('x2') }) } finally { $fs.Dispose(); $sha.Dispose() }
                    if ($got -ne $want) {
                        throw "$Archive has SHA-256 $got, but its .sha256 says $want (a damaged or altered download)"
                    }
                    Note "SHA-256 matches $Archive.sha256"
                }
                Add-Type -AssemblyName System.IO.Compression.FileSystem
                [IO.Compression.ZipFile]::ExtractToDirectory((Resolve-Path $Archive).Path, "$tmp\files")
                $bin = Get-ChildItem -Directory "$tmp\files\*\bin" | Select-Object -First 1
                if (-not $bin) { throw "$Archive is not a nabi toolchain (no bin\)" }
                $src = $bin.Parent.FullName
            }

            $full = (& "$src\bin\nabic.exe" --version).Split(' ')[1]
            if ($LASTEXITCODE) { throw "cannot run $src\bin\nabic.exe (an archive for another OS or CPU?)" }
            # The toolchain's own nabi installs it (and checks it).
            $env:NABI_HOME = $home_
            & "$src\bin\nabi.exe" -q toolchain install $full --from $src
            if ($LASTEXITCODE) { throw 'nabi toolchain install failed' }
            $carried = Test-Path "$src\lib\nabi\packages"
            & "$src\bin\nabi.exe" -q toolchain default $full
            if ($LASTEXITCODE) { throw 'nabi toolchain default failed' }
            & "$home_\bin\nabi.exe" --version | Out-Null
            if ($LASTEXITCODE) { throw "the installed proxy $home_\bin\nabi.exe does not run" }
        } finally {
            Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
        }
    } catch {
        Err $_.Exception.Message
        # Run as a file: a failing exit code; under iex, leave the shell open.
        if ($PSCommandPath) { exit 1 }
        return
    }

    # $Path as ~\.. when under the user's profile directory, for display only.
    function Shown([string]$Path) {
        if ($env:USERPROFILE -and $Path.StartsWith("$env:USERPROFILE\", [StringComparison]::OrdinalIgnoreCase)) {
            return '~' + $Path.Substring($env:USERPROFILE.Length)
        }
        $Path
    }
    # The installed toolchain's own copy, whatever a manifest here pins.
    if ($NoPackages -and $carried) {
        $env:NABI_TOOLCHAIN = $full
        & "$home_\bin\nabi.exe" -q component remove packages
        if ($LASTEXITCODE) { Err 'nabi is installed with the official packages; `nabi component remove packages` removes them' }
        Remove-Item env:NABI_TOOLCHAIN
    }
    $shown = Shown $home_
    Status 'Installed' "nabi $full to $shown"
    Note "toolchain in $home_\toolchains, proxies in $home_\bin"

    # A mirror's url as `dist` in config.nabion, which `nabi toolchain
    # default` just wrote: the field's value replaced, else put first. The
    # toolchain must still read the file, or it goes back as it was.
    $mirror = $dist.TrimEnd('/')
    if ($env:NABI_DIST -and $mirror -ne 'https://github.com/nabi-lang/nabi/releases') {
        $config = Join-Path $home_ 'config.nabion'
        $old = if (Test-Path $config) { [IO.File]::ReadAllText($config) } else { "Config {}`n" }
        $field = "dist: `"$mirror`""
        $re = [regex]'dist: *"[^"]*"'
        $new = if ($re.IsMatch($old)) { $re.Replace($old, { $field }, 1) }
            else {
                ([regex]'Config *\{ ?(\}?)').Replace($old, {
                    param($m)
                    $sep = if ($m.Groups[1].Value) { ' ' } elseif ($old.Substring($m.Index + $m.Length).StartsWith("`n") -or $old.Substring($m.Index + $m.Length).StartsWith("`r")) { ',' } else { ', ' }
                    "Config { $field$sep$($m.Groups[1].Value)"
                }, 1)
            }
        [IO.File]::WriteAllText($config, $new)
        & "$home_\bin\nabi.exe" -q toolchain list | Out-Null
        if ($LASTEXITCODE) {
            [IO.File]::WriteAllText($config, $old)
            Err "cannot add $field to $config; add it yourself for ``nabi toolchain update`` to use $mirror"
        } else {
            Status 'Configured' "nabi toolchain update from $mirror ($(Shown $config))"
        }
        $sources = Join-Path $home_ 'sources.nabion'
        if ($mirror -match '^https://dist\.nabi-lang\.org(/|$)' -and -not $NoIndexMirror -and -not (Test-Path $sources)) {
            [IO.File]::WriteAllText($sources, "Sources { replace: { `"https://github.com/nabi-lang/packages-index`": `"https://dist.nabi-lang.org/packages-index`" } }`n")
            Status 'Configured' "package index from https://dist.nabi-lang.org/packages-index ($(Shown $sources))"
        }
    }

    # Whether this PowerShell runs profile scripts (the execution policy
    # without this process's -ExecutionPolicy).
    function ProfilesRun {
        $policy = 'Undefined'
        foreach ($scope in 'MachinePolicy', 'UserPolicy', 'CurrentUser', 'LocalMachine') {
            $p = Get-ExecutionPolicy -Scope $scope
            if ($p -ne 'Undefined') { $policy = $p; break }
        }
        # Undefined: Restricted on Windows PowerShell, RemoteSigned on 7.
        if ($policy -eq 'Undefined') { return $PSVersionTable.PSEdition -eq 'Core' }
        $policy -notin 'Restricted', 'AllSigned'
    }

    Info ''
    $binDir = Join-Path $home_ 'bin'
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $parts = if ($userPath) { $userPath.Split(';') } else { @() }
    if ($NoModifyPath) {
        if ($parts -notcontains $binDir) {
            Info "Add $shown\bin to your PATH (then open a new terminal)."
            Info ''
        }
    } else {
        $changed = @()
        if ($parts -notcontains $binDir) {
            [Environment]::SetEnvironmentVariable('Path', (@($binDir) + $parts | Where-Object { $_ }) -join ';', 'User')
            $changed += 'the user PATH'
        }
        # nabi's completions; when `completions` fails there are none.
        $completions = Join-Path $home_ 'completions\nabi.ps1'
        New-Item -ItemType Directory -Force (Split-Path $completions) | Out-Null
        $script = & "$binDir\nabi.exe" completions powershell 2>$null
        if ($LASTEXITCODE) { $script = '' }
        Set-Content -Path $completions -Value $script -Encoding UTF8
        Note "PowerShell completions in $completions"
        $quoted = $completions.Replace("'", "''")
        $line = "if (Test-Path '$quoted') { . '$quoted' }"
        $userProfile = $PROFILE.CurrentUserAllHosts
        if (-not (ProfilesRun)) {
            Info "PowerShell does not run profile scripts here (execution policy), so for"
            Info "completions add this line to $(Shown $userProfile) once it does:"
            Info "  $line"
            Info ''
        } elseif (-not ((Test-Path $userProfile) -and (Get-Content $userProfile) -contains $line)) {
            New-Item -ItemType Directory -Force (Split-Path $userProfile) | Out-Null
            Add-Content -Path $userProfile -Value $line -Encoding UTF8
            $changed += Shown $userProfile
        }
        if ($changed) {
            Status 'Modified' ($changed -join ', ')
            Info ''
        }
        if ($env:Path.Split(';') -notcontains $binDir) {
            Info 'A new terminal finds nabi on PATH; to use it in this one, run:'
            Info "  `$env:Path = `"$binDir;`$env:Path`""
            Info ''
        }
    }
    # Downloaded, but the signature was not checked here: how to.
    if ($rel -and -not $signed) {
        Info 'SHA256SUMS was checked over HTTPS; its signature was not (no minisign on PATH).'
        Info "To check it, download SHA256SUMS and SHA256SUMS.minisig from $rel/, then:"
        Info "  minisign -Vm SHA256SUMS -P $releaseKey"
        Info "  gh attestation verify $name --repo nabi-lang/nabi"
        Info ''
    }
    Info 'Next steps:'
    Info '  nabi --version'
    Info '  nabi new hello; cd hello; nabi run'
}

Main $Archive $Key
