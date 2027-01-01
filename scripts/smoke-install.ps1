# End to end installer check. Run from an Administrator terminal on a test machine or VM.
# Installs the MSI silently, checks the service, API and CLI, then uninstalls and checks cleanup.
# Usage: powershell -ExecutionPolicy Bypass -File scripts\smoke-install.ps1 [-Msi path] [-Version x.y.z] [-KeepInstalled]
param(
    [string]$Msi = (Get-ChildItem "$PSScriptRoot\..\target\release\bundle\msi\*.msi" | Select-Object -First 1).FullName,
    # When set, the running agent must report this version.
    [string]$Version,
    [switch]$KeepInstalled
)
$ErrorActionPreference = 'Stop'
$failed = 0
function Check($name, [scriptblock]$test) {
    try { if (& $test) { Write-Host "PASS  $name"; return } } catch { }
    Write-Host "FAIL  $name" -ForegroundColor Red
    $script:failed++
}

$admin = (New-Object Security.Principal.WindowsPrincipal ([Security.Principal.WindowsIdentity]::GetCurrent())).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { throw 'Run this script from an Administrator terminal.' }
if (-not $Msi -or -not (Test-Path $Msi)) { throw 'MSI not found. Run npm run build first.' }
# From here on, report failures as FAIL lines instead of stopping. Windows PowerShell 5.1 turns
# stderr from native commands into errors, which would end the script under 'Stop'.
$ErrorActionPreference = 'Continue'

# A previous build with the same version blocks the install (error 1638). Remove it first.
$old = Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall' |
    ForEach-Object { Get-ItemProperty $_.PSPath } |
    Where-Object { $_.DisplayName -eq 'Keeprun' -and $_.PSChildName -like '{*}' }
foreach ($o in $old) {
    Write-Host "Removing installed Keeprun $($o.DisplayVersion) ($($o.PSChildName))"
    Start-Process msiexec -ArgumentList "/x $($o.PSChildName) /qn" -Wait | Out-Null
}

$log = Join-Path $env:TEMP 'keeprun-install.log'
Write-Host "Installing $Msi"
# KEEPRUN_DISABLE_UPDATES checks the policy component. Uninstall removes it again.
$p = Start-Process msiexec -ArgumentList "/i `"$Msi`" /qn KEEPRUN_DISABLE_UPDATES=1 /l*v `"$log`"" -Wait -PassThru
Check "msiexec install exit code 0 (log: $log)" { $p.ExitCode -eq 0 }

$dir = (Get-ItemProperty 'HKLM:\Software\Keeprun' -ErrorAction SilentlyContinue).InstallDir
if (-not $dir) { $dir = Join-Path $env:ProgramFiles 'Keeprun' }
Check 'Files installed' { (Test-Path "$dir\keeprun-agent.exe") -and (Test-Path "$dir\keeprun.exe") -and (Test-Path "$dir\keeprun-desktop.exe") }
# The service secures its data folder before it reports Running: allow a few seconds.
for ($i = 0; $i -lt 30 -and (Get-Service KeeprunAgent -ErrorAction SilentlyContinue).Status -ne 'Running'; $i++) { Start-Sleep -Milliseconds 500 }
Check 'Service KeeprunAgent running' { (Get-Service KeeprunAgent).Status -eq 'Running' }
Check 'Service start type is Automatic' { (Get-Service KeeprunAgent).StartType -eq 'Automatic' }
$token = "$env:ProgramData\Keeprun\agent.token"
Check 'Token file exists' { Test-Path $token }
Check 'Token not readable by Everyone or Users' { (Test-Path $token) -and -not ((icacls $token) -match 'Everyone|BUILTIN\\Users') }
Check 'Data folder closed to other users' { -not ((icacls "$env:ProgramData\Keeprun") -match 'Everyone|BUILTIN\\Users|Authenticated Users|CREATOR OWNER') }
Check 'Data folder owned by Administrators' { (Get-Acl "$env:ProgramData\Keeprun").Owner -eq 'BUILTIN\Administrators' }
Check 'Logs not readable by Users' { -not ((icacls "$env:ProgramData\Keeprun\agent.log") -match 'BUILTIN\\Users') }
Check 'Keeprun Users group exists' { net localgroup 'Keeprun Users' *> $null; $LASTEXITCODE -eq 0 }
Check 'Update policy written' { (Get-ItemProperty 'HKLM:\SOFTWARE\Policies\Keeprun' -ErrorAction Stop).DisableUpdates -eq 1 }
Check 'Install folder on machine PATH' { ([Environment]::GetEnvironmentVariable('Path', 'Machine') -split ';') -contains $dir.TrimEnd('\') }

$ok = $false
for ($i = 0; $i -lt 20 -and -not $ok; $i++) {
    try { $h = Invoke-RestMethod http://127.0.0.1:7171/health; $ok = $h.ok } catch { Start-Sleep -Milliseconds 500 }
}
Check 'API /health on 7171 reports prod' { $ok -and $h.env -eq 'prod' }
if ($Version) { Check "Agent reports version $Version" { $ok -and $h.version -eq $Version } }
Check 'CLI status' { & "$dir\keeprun.exe" status *> $null; $LASTEXITCODE -eq 0 }

# Keeprun's clients use the pipe; the port takes the token, for scripts.
Check 'Pipe \\.\pipe\keeprun exists' { [System.IO.Directory]::GetFiles('\\.\pipe\') -contains '\\.\pipe\keeprun' }
Check 'CLI reaches the agent over the pipe' { (& "$dir\keeprun.exe" status | Out-String) -match 'Agent\s+running' }
Check 'Port refuses a request without the token' {
    try { Invoke-RestMethod http://127.0.0.1:7171/apps | Out-Null; $false } catch { $_.Exception.Response.StatusCode.value__ -eq 401 }
}
Check 'Port accepts the token' {
    $t = (Get-Content $token -Raw).Trim()
    Invoke-RestMethod http://127.0.0.1:7171/apps -Headers @{ Authorization = "Bearer $t" } | Out-Null; $true
}

# Add, start and stop a real app through the installed CLI.
$app = Join-Path $env:TEMP 'keeprun-smoke-app'
New-Item -ItemType Directory -Force $app | Out-Null
Set-Content "$app\run.cmd" "@echo smoke ok`r`n@ping -n 600 127.0.0.1 > nul"
& "$dir\keeprun.exe" rm smoke-app *> $null
Check 'CLI add and start app' { & "$dir\keeprun.exe" add smoke-app --cwd $app --start -- run.cmd *> $null; $LASTEXITCODE -eq 0 }
Start-Sleep -Seconds 2
Check 'App is running' { (& "$dir\keeprun.exe" --json list | Out-String | ConvertFrom-Json | ForEach-Object { $_ } | Where-Object id -eq 'smoke-app').state -eq 'running' }
Check 'App logs captured' { (& "$dir\keeprun.exe" logs smoke-app -n 20) -match 'smoke ok' }
Check 'Task runs and reports exit code' { & "$dir\keeprun.exe" run smoke-app -- exit /b 3 *> $null; $LASTEXITCODE -eq 3 }
Check 'CLI stop app' { & "$dir\keeprun.exe" stop smoke-app *> $null; $LASTEXITCODE -eq 0 }

# Run as another account: a program with fewer rights, in the app and in its tasks.
$limited = Join-Path $env:SystemDrive 'keeprun-smoke-runas'
New-Item -ItemType Directory -Force $limited | Out-Null
# Only administrators at first, so Keeprun has to say that the account cannot open the folder.
icacls $limited /inheritance:r /grant '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' *> $null
Set-Content "$limited\app.ps1" @'
"user=$([Security.Principal.WindowsIdentity]::GetCurrent().User.Value)"
"mark=$env:SMOKE_MARK"
$f = Join-Path $env:TEMP "keeprun-smoke-$PID.txt"
try { Set-Content $f 'x' -ErrorAction Stop; Remove-Item $f; 'temp=ok' } catch { 'temp=failed' }
try { Get-Content "$env:ProgramData\Keeprun\agent.token" -ErrorAction Stop | Out-Null; 'token=read' } catch { 'token=refused' }
[Console]::Error.WriteLine('stderr=ok')
'@
Set-Content "$limited\who.ps1" '[Security.Principal.WindowsIdentity]::GetCurrent().User.Value'
# Node ends by itself on Ctrl+Break and says so: proof that a stop is a request, not a kill.
Set-Content "$limited\serve.js" "process.on('SIGBREAK', () => { console.log('break=ok'); process.exit(0); }); setInterval(() => {}, 1000); console.log('ready=ok');"
Set-Content "$limited\run.cmd" "@powershell -NoProfile -ExecutionPolicy Bypass -File app.ps1`r`n@node serve.js"
$kr = "$dir\keeprun.exe"
& $kr rm smoke-runas *> $null
& $kr add smoke-runas --cwd $limited -e SMOKE_MARK=a-b -- run.cmd *> $null
Check 'Run as refuses an account with a password' { & $kr set smoke-runas --run-as 'CONTOSO\jdoe' *> $null; $LASTEXITCODE -ne 0 }
Check 'Run as refuses a managed account it cannot sign in as' { (& $kr set smoke-runas --run-as 'CONTOSO\nobody$' 2>&1 | Out-String) -match 'Cannot sign in' -and $LASTEXITCODE -ne 0 }
$said = & $kr set smoke-runas --run-as NetworkService 2>&1 | Out-String
Check 'Run as is saved' { (& $kr --json list | Out-String | ConvertFrom-Json | ForEach-Object { $_ } | Where-Object id -eq 'smoke-runas').run_as -eq 'NT AUTHORITY\NetworkService' }
Check 'A folder the account cannot open is reported with the command' { $said -match 'icacls .*S-1-5-20' }
Check 'The app does not run without access to its folder' { & $kr start smoke-runas *> $null; Start-Sleep 3; -not ((& $kr logs smoke-runas -n 50 | Out-String) -match 'ready=ok') }
& $kr stop smoke-runas *> $null
Set-Content "$env:TEMP\keeprun-grant.cmd" ([regex]'icacls .*').Match($said).Value.Trim()
& "$env:TEMP\keeprun-grant.cmd" *> $null
Remove-Item "$env:TEMP\keeprun-grant.cmd" -ErrorAction SilentlyContinue
& $kr start smoke-runas *> $null
$text = ''
for ($i = 0; $i -lt 40 -and $text -notmatch 'ready=ok'; $i++) { Start-Sleep -Milliseconds 500; $text = & $kr logs smoke-runas -n 100 2>&1 | Out-String }
Check 'The reported command gives access and the app starts' { $text -match 'ready=ok' }
Check 'App runs as NetworkService' { $text -match 'user=S-1-5-20\b' }
Check 'App gets its variables' { $text -match 'mark=a-b' }
Check 'App has a TEMP folder of its own' { $text -match 'temp=ok' }
Check 'App cannot read the agent token' { $text -match 'token=refused' }
Check 'App errors are captured' { $text -match 'stderr=ok' }
$who = 'powershell', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', 'who.ps1'
$task = & $kr run smoke-runas -- @who 2>&1 | Out-String
Check 'A task runs as the same account' { $task -match 'S-1-5-20\b' }
Check 'The exit code of a task comes through' { & $kr run smoke-runas -- exit /b 3 *> $null; $LASTEXITCODE -eq 3 }
& $kr start smoke-app *> $null
& $kr stop smoke-runas *> $null
$text = & $kr logs smoke-runas -n 100 | Out-String
Check 'Stop asks the app to end' { $text -match 'break=ok' -and $text -notmatch 'Did not stop in time' }
Check 'Stopping it leaves other apps running' { (& $kr --json list | Out-String | ConvertFrom-Json | ForEach-Object { $_ } | Where-Object id -eq 'smoke-app').state -eq 'running' }
if ($failed) { Write-Host $said; Write-Host $text; Write-Host $task }
& $kr stop smoke-app *> $null
$undo = & $kr set smoke-runas --run-as none 2>&1 | Out-String
Check 'Going back names the command that removes the access' { $undo -match 'icacls .*/remove:g "\*S-1-5-20"' }
Check 'Back to LocalSystem' { (& $kr run smoke-runas -- @who 2>&1 | Out-String) -match 'S-1-5-18\b' }
& $kr rm smoke-runas *> $null
Remove-Item -Recurse -Force $limited -ErrorAction SilentlyContinue

# Automatic updates by the service alone: no desktop app, and repositories that belong to other
# accounts than the one Git runs as. Once as LocalSystem, once as the app's own account.
$auto = Join-Path $env:SystemDrive 'keeprun-smoke-auto'
Remove-Item -Recurse -Force $auto -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $auto | Out-Null
icacls $auto /grant '*S-1-5-20:(OI)(CI)M' *> $null
$g = '-c', 'user.name=smoke', '-c', 'user.email=smoke@example.com', '-c', 'core.autocrlf=false'
function Get-App([string]$id) { & $kr --json list | Out-String | ConvertFrom-Json | ForEach-Object { $_ } | Where-Object id -eq $id }
function Publish-Version([string]$src, [string]$version) {
    Set-Content "$src\run.cmd" "@echo code $version`r`n@ping -n 600 127.0.0.1 > nul"
    Set-Content "$src\keeprun.json" '{ "run": "run.cmd", "build": "echo built" }'
    git -C $src add . *> $null
    git -C $src @g commit -qm $version *> $null
}
# The account Git runs as owns the repository it fetches from, as Git demands for a local one.
$cases = @(
    @{ Id = 'smoke-auto'; Git = '*S-1-5-18'; Folder = '*S-1-5-20'; RunAs = 'none' },
    @{ Id = 'smoke-auto-as'; Git = '*S-1-5-20'; Folder = '*S-1-5-18'; RunAs = 'NetworkService' }
)
foreach ($c in $cases) {
    $src = "$auto\$($c.Id)-src"; $origin = "$auto\$($c.Id).git"; $clone = "$auto\$($c.Id)"
    git init -q -b main $src *> $null
    Publish-Version $src 'v1'
    git clone -q --bare $src $origin *> $null
    git clone -q $origin $clone *> $null
    & $kr add $c.Id --cwd $clone *> $null
    & $kr set $c.Id --run-as $c.RunAs *> $null
    & $kr start $c.Id *> $null
    Publish-Version $src 'v2'
    git -C $src push -q $origin main *> $null
    icacls $origin /setowner $c.Git /T /C /Q *> $null
    icacls $clone /setowner $c.Folder /T /C /Q *> $null
    & $kr set $c.Id --auto-update now *> $null
}
foreach ($c in $cases) {
    $a = $null
    for ($i = 0; $i -lt 90; $i++) {
        $a = Get-App $c.Id
        if ($a.update -and -not $a.update.running) { break }
        Start-Sleep -Seconds 1
    }
    $text = & $kr logs $c.Id -n 100 | Out-String
    Check "$($c.Id): the service updates the app on its own" { $a.update.automatic -and -not $a.update.error -and $a.service_updates }
    Check "$($c.Id): the new code runs, and the log begins with it" { $a.state -eq 'running' -and $text -match 'code v2' -and $text -notmatch 'code v1' }
    Check "$($c.Id): the events name the update" { (& $kr events $c.Id -n 20 | Out-String) -match 'New commits: 1' }
    if ($failed) { Write-Host ($a | ConvertTo-Json -Depth 6); Write-Host $text }
    & $kr stop $c.Id *> $null
    & $kr rm $c.Id *> $null
}
Remove-Item -Recurse -Force $auto -ErrorAction SilentlyContinue

# An app that stays down is an error in the Windows Event Log.
& $kr add smoke-down --cwd $app -- exit 4 *> $null
& $kr set smoke-down --max-restarts 1 *> $null
& $kr start smoke-down *> $null
for ($i = 0; $i -lt 40 -and (Get-App 'smoke-down').state -ne 'failed'; $i++) { Start-Sleep -Milliseconds 500 }
Start-Sleep -Seconds 1
Check 'An app that stays down is in the Event Log' {
    [bool](Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = 'Keeprun'; Level = 2 } -MaxEvents 5 -ErrorAction Stop | Where-Object { $_.Message -match 'smoke-down' })
}
& $kr rm smoke-down *> $null

# An account outside Keeprun Users is refused by Windows and told why; once in the group, it
# gets in through the pipe's client access (not the Administrators entry), and agent.log names it.
$outsider = 'krsmoke' + (Get-Random -Maximum 99999)
$chars = [char[]]'abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789'
$pass = -join (1..20 | ForEach-Object { $chars | Get-Random }) + '!a1'
$secure = ConvertTo-SecureString $pass -AsPlainText -Force
$out = Join-Path $env:TEMP "$outsider.txt"
function Invoke-AsOutsider([string]$command) {
    $cred = New-Object Management.Automation.PSCredential ".\$outsider", $secure
    $p = Start-Process "$dir\keeprun.exe" -ArgumentList $command -Credential $cred -LoadUserProfile `
        -WorkingDirectory $env:SystemRoot -RedirectStandardError $out -NoNewWindow -Wait -PassThru
    $p.ExitCode
}
try {
    New-LocalUser $outsider -Password $secure -PasswordNeverExpires -ErrorAction Stop | Out-Null
    $code = Invoke-AsOutsider 'list'
    Check 'Pipe refuses a user outside Keeprun Users' { $code -ne 0 -and (Get-Content $out -Raw) -match 'Keeprun Users' }
    net localgroup 'Keeprun Users' $outsider /add *> $null
    Check 'Pipe admits a member of Keeprun Users' { (Invoke-AsOutsider 'list') -eq 0 }
    Check 'Member starts an app over the pipe' { (Invoke-AsOutsider 'start smoke-app') -eq 0 }
    $named = $false
    for ($i = 0; $i -lt 10 -and -not $named; $i++) {
        $named = (Get-Content "$env:ProgramData\Keeprun\agent.log" -Raw) -match "user=[^ ]*\\$outsider"
        if (-not $named) { Start-Sleep -Milliseconds 500 }
    }
    Check 'agent.log names the member who made a change' { $named }
    Check 'App events name the member' { (& "$dir\keeprun.exe" events smoke-app -n 5 | Out-String) -match [regex]::Escape($outsider) }
    & "$dir\keeprun.exe" stop smoke-app *> $null
} catch {
    # On CI the check must run: a skip there would hide a broken pipe ACL.
    if ($env:CI) { Check "Pipe checks with a test account ($($_.Exception.Message))" { $false } }
    else { Write-Host "SKIP  Pipe checks with a test account ($($_.Exception.Message))" }
} finally {
    net localgroup 'Keeprun Users' $outsider /delete *> $null
    Remove-LocalUser $outsider -ErrorAction SilentlyContinue
    Get-CimInstance Win32_UserProfile | Where-Object { $_.LocalPath -like "*\$outsider" } | Remove-CimInstance -ErrorAction SilentlyContinue
    Remove-Item $out -ErrorAction SilentlyContinue
}

# Port change: the service restarts on the new port and the CLI follows the config file.
Check 'set-port 7272' { & "$dir\keeprun-agent.exe" set-port 7272 *> $null; $LASTEXITCODE -eq 0 }
$ok = $false
for ($i = 0; $i -lt 20 -and -not $ok; $i++) {
    try { $ok = (Invoke-RestMethod http://127.0.0.1:7272/health).ok } catch { Start-Sleep -Milliseconds 500 }
}
Check 'API answers on 7272' { $ok }
Check 'CLI follows the new port' { & "$dir\keeprun.exe" list *> $null; $LASTEXITCODE -eq 0 }
& "$dir\keeprun-agent.exe" set-port 7171 *> $null
# The service restarts on the old port: wait for its pipe before removing the app.
for ($i = 0; $i -lt 20; $i++) { & "$dir\keeprun.exe" list *> $null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 500 }
Check 'CLI removes app' { & "$dir\keeprun.exe" rm smoke-app *> $null; $LASTEXITCODE -eq 0 }

$r = Start-Process msiexec -ArgumentList "/fa `"$Msi`" /qn /l*v `"$log.repair`"" -Wait -PassThru
Check 'MSI repair exit code 0' { $r.ExitCode -eq 0 }
Start-Sleep -Seconds 2
Check 'Service running after repair' { (Get-Service KeeprunAgent).Status -eq 'Running' }

if (-not $KeepInstalled) {
    Write-Host 'Uninstalling'
    $u = Start-Process msiexec -ArgumentList "/x `"$Msi`" /qn /l*v `"$log.uninstall`"" -Wait -PassThru
    Check 'msiexec uninstall exit code 0' { $u.ExitCode -eq 0 }
    Check 'Service removed' { -not (Get-Service KeeprunAgent -ErrorAction SilentlyContinue) }
    Check 'PATH entry removed' { -not (([Environment]::GetEnvironmentVariable('Path', 'Machine') -split ';') -contains $dir.TrimEnd('\')) }
    Check 'Update policy removed' { -not (Get-ItemProperty 'HKLM:\SOFTWARE\Policies\Keeprun' -ErrorAction SilentlyContinue).DisableUpdates }
    Check 'Data folder kept' { Test-Path "$env:ProgramData\Keeprun" }
}

Remove-Item -Recurse -Force $app -ErrorAction SilentlyContinue
if ($failed) { Write-Host "$failed check(s) failed." -ForegroundColor Red; exit 1 }
Write-Host 'All checks passed.'
# The result is the checks, not the exit code of the last native command.
exit 0
