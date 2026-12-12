# Install Keeprun with one line in PowerShell:
#
#   irm https://keeprun.app/install.ps1 | iex
#
# Downloads the Keeprun {{VERSION}} MSI, checks its SHA-256, installs it with no installer
# screens and opens the Keeprun desktop app. Windows asks once for administrator approval
# (UAC), unless this PowerShell already runs as Administrator.
#
# Options, set before running:
#   $env:KEEPRUN_NO_LAUNCH = '1'   do not open the desktop app afterwards
#   $env:KEEPRUN_PORT = '7272'     agent API port (default 7171)
#   $env:KEEPRUN_DRY_RUN = '1'     download and check the MSI, install nothing
#
# Read it first: irm https://keeprun.app/install.ps1 -OutFile install.ps1; notepad install.ps1
#
# This file is filled in by the website build (scripts/build-site.mjs) with the latest release.
# It never calls exit, which would close the window it runs in under iex.

function Install-Keeprun {
    $ErrorActionPreference = 'Stop'
    # The progress bar makes downloads many times slower in Windows PowerShell 5.1.
    $ProgressPreference = 'SilentlyContinue'

    $version = '{{VERSION}}'
    $url = '{{MSI_URL}}'
    $sha256 = '{{MSI_SHA256}}'

    if (-not $version) {
        throw 'Keeprun has no published release yet. See https://github.com/{{REPO}}/releases'
    }
    if ($env:OS -ne 'Windows_NT' -or -not [Environment]::Is64BitOperatingSystem) {
        throw 'Keeprun needs 64-bit Windows 10, 11 or Windows Server 2016 or later.'
    }

    $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    $elevated = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    $dry = $env:KEEPRUN_DRY_RUN -eq '1'

    $installed = Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue |
        Get-ItemProperty -ErrorAction SilentlyContinue |
        Where-Object { $_.DisplayName -eq 'Keeprun' } |
        Select-Object -First 1
    $current = $installed -and $installed.DisplayVersion -and ([version]$installed.DisplayVersion -ge [version]$version)

    if ($current -and -not $dry) {
        Write-Host "Keeprun $($installed.DisplayVersion) is already installed."
    } else {
        $msi = Join-Path ([IO.Path]::GetTempPath()) "Keeprun_$($version)_x64_en-US.msi"
        Write-Host "Downloading Keeprun $version..."
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        Invoke-WebRequest -Uri $url -OutFile $msi -UseBasicParsing
        $got = (Get-FileHash -Path $msi -Algorithm SHA256).Hash
        if ($got -ne $sha256) {
            Remove-Item $msi -Force -ErrorAction SilentlyContinue
            throw "The download does not match the published SHA-256 ($got, expected $sha256). Nothing was installed."
        }
        if ($dry) {
            Remove-Item $msi -Force -ErrorAction SilentlyContinue
            Write-Host "Dry run: the download matches SHA-256 $sha256. Nothing was installed."
            return
        }

        $log = Join-Path ([IO.Path]::GetTempPath()) 'keeprun-install.log'
        $msiArgs = @('/i', "`"$msi`"", '/qn', '/norestart', '/L*v', "`"$log`"")
        # Grant access to the person running this, not to the administrator who approves the
        # prompt, who can be someone else (the MSI defaults to the elevated account).
        if (-not $elevated) { $msiArgs += "KEEPRUN_USER=`"$env:USERDOMAIN\$env:USERNAME`"" }
        if ($env:KEEPRUN_PORT) { $msiArgs += "KEEPRUN_PORT=$([int]$env:KEEPRUN_PORT)" }

        Write-Host 'Installing (approve the Windows prompt if one appears)...'
        try {
            if ($elevated) {
                $p = Start-Process msiexec.exe -ArgumentList $msiArgs -Wait -PassThru
            } else {
                $p = Start-Process msiexec.exe -ArgumentList $msiArgs -Verb RunAs -Wait -PassThru
            }
        } catch {
            throw 'Keeprun needs administrator approval to install, and it was not given. Nothing was installed.'
        }
        if ($p.ExitCode -eq 1602) { throw 'The install was cancelled. Nothing was installed.' }
        if ($p.ExitCode -notin 0, 3010) {
            throw "The installer failed with code $($p.ExitCode). Log: $log"
        }
        Remove-Item $msi -Force -ErrorAction SilentlyContinue

        # Wait for the service, so the CLI and the app work right away.
        $deadline = (Get-Date).AddSeconds(30)
        while ((Get-Date) -lt $deadline) {
            $svc = Get-Service KeeprunAgent -ErrorAction SilentlyContinue
            if ($svc -and $svc.Status -eq 'Running') { break }
            Start-Sleep -Milliseconds 500
        }
        Write-Host "Keeprun $version is installed."
        if ($p.ExitCode -eq 3010) { Write-Host 'Restart Windows to finish the install.' }
    }

    $dir = (Get-ItemProperty 'HKLM:\Software\Keeprun' -ErrorAction SilentlyContinue).InstallDir
    if (-not $dir) { $dir = Join-Path $env:ProgramFiles 'Keeprun' }

    # This window started before the install: give it the new PATH so kr works here now.
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
    Write-Host "CLI: kr (other terminals opened before the install: $(Join-Path $dir 'kr.exe'))"

    $app = Join-Path $dir 'keeprun-desktop.exe'
    if ($env:KEEPRUN_NO_LAUNCH -ne '1' -and (Test-Path $app)) {
        if ($elevated) {
            # Open the app as the signed-in user, not as Administrator.
            Start-Process explorer.exe -ArgumentList "`"$app`""
        } else {
            Start-Process $app
        }
    }
}

try {
    Install-Keeprun
} catch {
    Write-Host "Keeprun was not installed: $($_.Exception.Message)" -ForegroundColor Red
}
