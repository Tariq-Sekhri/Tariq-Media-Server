param(
    [Parameter(Mandatory = $true)][string]$LogPath,
    [int]$IntervalSeconds = 2,
    [int]$HeartbeatSeconds = 300,
    [long]$MaxLogBytes = 20MB
)

# Records machine-wide disk, memory and CPU pressure so a TMS playback freeze
# can be matched to what the computer was doing at that moment. Normal samples
# stay in memory; when a sample looks stressed, the recent history and the
# busiest processes are written to the log.

$ErrorActionPreference = 'Stop'
$mutex = New-Object System.Threading.Mutex($false, 'Local\TmsSystemStallSampler')
if (!$mutex.WaitOne(0)) { exit 0 }

$counters = @(
    '\PhysicalDisk(_Total)\Avg. Disk Queue Length',
    '\PhysicalDisk(_Total)\Avg. Disk sec/Read',
    '\PhysicalDisk(_Total)\Avg. Disk sec/Write',
    '\PhysicalDisk(_Total)\Disk Read Bytes/sec',
    '\PhysicalDisk(_Total)\Disk Write Bytes/sec',
    '\PhysicalDisk(_Total)\% Idle Time',
    '\Memory\Available MBytes',
    '\Memory\Modified Page List Bytes',
    '\Memory\Pages/sec',
    '\Processor(_Total)\% Processor Time'
)
$history = New-Object System.Collections.Generic.Queue[string]
$lastHeartbeat = [DateTime]::MinValue
$lastDetail = [DateTime]::MinValue

function Write-SamplerLog([string]$line) {
    try {
        if ((Test-Path $LogPath) -and (Get-Item $LogPath).Length -gt $MaxLogBytes) {
            Move-Item -Force $LogPath ($LogPath + '.old')
        }
        Add-Content -Path $LogPath -Value $line -Encoding utf8
    } catch {}
}

function Get-BusyProcesses {
    $rows = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process |
        Where-Object { $_.Name -ne '_Total' -and $_.Name -ne 'Idle' }
    $io = $rows | Sort-Object { $_.IOReadBytesPersec + $_.IOWriteBytesPersec } -Descending | Select-Object -First 6 |
        ForEach-Object { '{0}({1}) r={2:N1} w={3:N1}MB/s' -f $_.Name, $_.IDProcess, ($_.IOReadBytesPersec / 1MB), ($_.IOWriteBytesPersec / 1MB) }
    $cpu = $rows | Sort-Object PercentProcessorTime -Descending | Select-Object -First 5 |
        ForEach-Object { '{0}({1}) {2}%' -f $_.Name, $_.IDProcess, $_.PercentProcessorTime }
    $memory = $rows | Sort-Object WorkingSetPrivate -Descending | Select-Object -First 4 |
        ForEach-Object { '{0}({1}) {2:N0}MB' -f $_.Name, $_.IDProcess, ($_.WorkingSetPrivate / 1MB) }
    "  io: $($io -join '; ')`n  cpu: $($cpu -join '; ')`n  mem: $($memory -join '; ')"
}

Write-SamplerLog ("[{0:o}] sampler started pid={1} interval={2}s" -f (Get-Date), $PID, $IntervalSeconds)
while ($true) {
    try {
        $started = Get-Date
        $values = @{}
        foreach ($sample in (Get-Counter -Counter $counters -SampleInterval $IntervalSeconds -MaxSamples 1 -ErrorAction SilentlyContinue).CounterSamples) {
            $values[($sample.Path -replace '^\\\\[^\\]+\\', '')] = $sample.CookedValue
        }
        $queue = [double]$values['physicaldisk(_total)\avg. disk queue length']
        $readMs = [double]$values['physicaldisk(_total)\avg. disk sec/read'] * 1000
        $writeMs = [double]$values['physicaldisk(_total)\avg. disk sec/write'] * 1000
        $availableMb = [double]$values['memory\available mbytes']
        $modifiedMb = [double]$values['memory\modified page list bytes'] / 1MB
        $cpu = [double]$values['processor(_total)\% processor time']
        # Get-Counter itself stalls when the machine freezes; that gap is evidence too.
        $elapsed = ((Get-Date) - $started).TotalSeconds
        $line = '[{0:o}] q={1:N1} rd={2:N0}ms wr={3:N0}ms read={4:N1}MB/s write={5:N1}MB/s idle={6:N0}% availMB={7:N0} modifiedMB={8:N0} pages/s={9:N0} cpu={10:N0}% sample_s={11:N1}' -f `
            $started, $queue, $readMs, $writeMs, ([double]$values['physicaldisk(_total)\disk read bytes/sec'] / 1MB),
            ([double]$values['physicaldisk(_total)\disk write bytes/sec'] / 1MB), [double]$values['physicaldisk(_total)\% idle time'],
            $availableMb, $modifiedMb, [double]$values['memory\pages/sec'], $cpu, $elapsed
        $stressed = $queue -ge 64 -or $readMs -ge 150 -or $writeMs -ge 300 -or $availableMb -lt 2048 -or $cpu -ge 95 -or $elapsed -ge ($IntervalSeconds + 3)
        if ($stressed) {
            while ($history.Count -gt 0) { Write-SamplerLog ('  before ' + $history.Dequeue()) }
            Write-SamplerLog ('STRESS ' + $line)
            # The per-process WMI query is itself expensive; keep it occasional.
            if (((Get-Date) - $lastDetail).TotalSeconds -ge 60) {
                Write-SamplerLog (Get-BusyProcesses)
                $lastDetail = Get-Date
            }
        } else {
            $history.Enqueue($line)
            while ($history.Count -gt 5) { [void]$history.Dequeue() }
            if (((Get-Date) - $lastHeartbeat).TotalSeconds -ge $HeartbeatSeconds) {
                Write-SamplerLog ('ok ' + $line)
                $lastHeartbeat = Get-Date
            }
        }
    } catch {
        Write-SamplerLog ("[{0:o}] sampler error: {1}" -f (Get-Date), $_.Exception.Message)
        Start-Sleep -Seconds $IntervalSeconds
    }
}
