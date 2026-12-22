$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'tms-hidden.ps1')
Hide-TmsConsoleWindow

$requestRoot = 'C:\Users\Public\Documents\TMS Folder Picker'
New-Item -ItemType Directory -Force -Path $requestRoot | Out-Null
$brokerStarted = Get-Date
$readyPath = Join-Path $requestRoot 'broker.ready'
$pickerScript = Join-Path $PSScriptRoot 'tms-folder-picker.ps1'
$readyInterval = [TimeSpan]::FromSeconds(5)
$lastReady = [DateTime]::MinValue

function Update-BrokerReady {
    [System.IO.File]::WriteAllText(
        $readyPath,
        [DateTime]::UtcNow.ToString('O'),
        [System.Text.Encoding]::UTF8)
}

Update-BrokerReady

while ($true) {
    if ([DateTime]::UtcNow - $lastReady -ge $readyInterval) {
        Update-BrokerReady
        $lastReady = [DateTime]::UtcNow
    }
    $request = Get-ChildItem -LiteralPath $requestRoot -Filter 'tms-folder-picker-*.request' -File -ErrorAction SilentlyContinue |
        Where-Object { $_.LastWriteTime -ge $brokerStarted -and $_.BaseName -match '^tms-folder-picker-[0-9a-f-]{36}$' } |
        Sort-Object LastWriteTime |
        Select-Object -First 1

    if (-not $request) {
        Start-Sleep -Milliseconds 250
        continue
    }

    # Request files only say "open the picker". This folder is writable by every
    # account on the PC, so nothing in it may be executed.
    try {
        Remove-Item -LiteralPath $request.FullName -Force -ErrorAction Stop
    } catch {
        Start-Sleep -Milliseconds 100
        continue
    }

    $resultPath = Join-Path $requestRoot ($request.BaseName + '.txt')
    try {
        & (Join-Path $PSHOME 'powershell.exe') `
            -NoProfile `
            -STA `
            -WindowStyle Hidden `
            -ExecutionPolicy Bypass `
            -File $pickerScript `
            $resultPath
        if ($LASTEXITCODE -ne 0 -and !(Test-Path -LiteralPath "$resultPath.error")) {
            throw "Folder picker process exited with code $LASTEXITCODE."
        }
    } catch {
        [System.IO.File]::WriteAllText(
            "$resultPath.error",
            ($_ | Out-String),
            [System.Text.Encoding]::UTF8)
    }
}
