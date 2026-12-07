# Playback-aware restart deferral shared by the backend and frontend
# watchers. A restart while someone is watching kills their stream, so a new
# build waits until playback is idle.

$TmsPlaybackDeferLogInterval = [TimeSpan]::FromMinutes(10)

function Test-TmsPlaybackActive {
    param([int]$BackendPort = 8787)
    try {
        $status = Invoke-RestMethod -Uri "http://127.0.0.1:$BackendPort/api/playback/active" -TimeoutSec 3 -ErrorAction Stop
        return [bool]$status.active
    } catch {
        # An older backend has no playback endpoint. A timeout or transient
        # server error must not end an already confirmed playback deferral.
        if ($_.Exception.Response -and [int]$_.Exception.Response.StatusCode -eq 404) {
            return $false
        }
        return $null
    }
}

# Returns $true when the caller may restart now. Logs at most once per
# interval through the supplied script block while it is deferring.
function Test-TmsRestartAllowed {
    param(
        [Parameter(Mandatory = $true)][hashtable]$State,
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][scriptblock]$Log,
        [int]$BackendPort = 8787
    )
    $now = [DateTime]::UtcNow
    $active = Test-TmsPlaybackActive -BackendPort $BackendPort
    if ($active -eq $false -or ($null -eq $active -and !$State.DeferredSince)) {
        if ($State.DeferredSince) {
            & $Log "Playback idle; applying deferred $Name restart."
        }
        return $true
    }
    if (!$State.DeferredSince) {
        $State.DeferredSince = $now
    }
    if (!$State.LastLog -or ($now - $State.LastLog) -ge $TmsPlaybackDeferLogInterval) {
        & $Log "Deferred $Name restart: playback active"
        $State.LastLog = $now
    }
    return $false
}

function Reset-TmsRestartDeferral {
    param([Parameter(Mandatory = $true)][hashtable]$State)
    $State.DeferredSince = $null
    $State.LastLog = $null
}
