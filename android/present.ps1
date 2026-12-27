param([int]$Seconds=10)
$layer=(adb shell dumpsys SurfaceFlinger --list | Select-String 'SurfaceView\[local.gallery/local.gallery.Gallery\]\(BLAST\)#\d+' | Select-Object -First 1).Matches.Value
if(!$layer){throw 'Gallery surface unavailable'}
$times=[Collections.Generic.HashSet[long]]::new()
# The latency ring may still contain frames from before this gesture.
$baseline=0L
adb shell "dumpsys SurfaceFlinger --latency '$layer'" | ForEach-Object {
    if($_ -match '^\d+\s+(\d+)\s+\d+' -and [long]$Matches[1] -lt [long]::MaxValue){
        $baseline=[Math]::Max($baseline,[long]$Matches[1])
    }
}
$timer=[Diagnostics.Stopwatch]::StartNew()
while($timer.Elapsed.TotalSeconds -lt $Seconds){
    adb shell "dumpsys SurfaceFlinger --latency '$layer'" | ForEach-Object {
        if($_ -match '^\d+\s+(\d+)\s+\d+' -and [long]$Matches[1] -gt $baseline -and [long]$Matches[1] -lt [long]::MaxValue){
            $null=$times.Add([long]$Matches[1])
        }
    }
    Start-Sleep -Milliseconds 450
}
$t=@($times | Sort-Object)
if($t.Count -lt 2){throw 'No presentation intervals'}
$intervals=@(for($i=1;$i -lt $t.Count;$i++){($t[$i]-$t[$i-1])/1e6}) | Sort-Object
[pscustomobject]@{frames=$t.Count;span_s=($t[-1]-$t[0])/1e9;p50_ms=$intervals[[int]($intervals.Count*.5)];p95_ms=$intervals[[Math]::Ceiling($intervals.Count*.95)-1];p99_ms=$intervals[[Math]::Ceiling($intervals.Count*.99)-1]}
