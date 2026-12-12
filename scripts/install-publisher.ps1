# Run once from the signing account. The task uses a pinned copy of the
# publisher, independent of the branch open in the development checkout.
$ErrorActionPreference = 'Stop'
$homeDir = Join-Path $env:USERPROFILE '.protonncord'
if (!(Test-Path -LiteralPath (Join-Path $homeDir 'release.key'))) {
    throw 'The signing account needs its existing release.key.'
}
$python = (Get-Command python.exe).Source
& $python -c 'import tomllib'
if ($LASTEXITCODE -ne 0) { throw 'Python 3.11 or later is required.' }
$pythonw = Join-Path (Split-Path $python) 'pythonw.exe'
if (!(Test-Path -LiteralPath $pythonw)) { throw 'pythonw.exe is required.' }
$script = Join-Path $homeDir 'publish-phoenix.py'
$log = Join-Path $homeDir 'publish-phoenix.log'
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'publish.py') -Destination $script
$action = New-ScheduledTaskAction -Execute $pythonw -Argument "-I `"$script`" --log `"$log`"" -WorkingDirectory $homeDir
$trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddHours(4) -RepetitionInterval (New-TimeSpan -Hours 4)
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -MultipleInstances IgnoreNew -ExecutionTimeLimit (New-TimeSpan -Hours 3) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
$principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Limited
Register-ScheduledTask -TaskName 'ProtonnCord Phoenix Release' -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force
