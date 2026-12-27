param([Parameter(Mandatory)][string]$Directory, [int]$Repeat = 1,
    [int]$Frames = 0, [int]$Cycles = 1, [ValidateRange(1,3)][int]$Ring = 2,
    [switch]$Copy, [switch]$Software, [switch]$Animated, [switch]$Pause)
$ErrorActionPreference = 'Stop'
$memory = [Diagnostics.PerformanceCounterCategory]::new('GPU Process Memory')
$engine = [Diagnostics.PerformanceCounterCategory]::new('GPU Engine')
$null = $engine.GetInstanceNames()
$null = $memory.GetInstanceNames()
$modes = '', '--grid 3x3', '--animated', '--animated --grid 3x3'
if ($Frames) { $modes = if ($Animated) { '--animated' } else { '' } }
foreach ($round in 1..$Repeat) {
    foreach ($options in $modes) {
        Write-Output "round=$round options=[$options]"
        $start = [Diagnostics.ProcessStartInfo]::new("$PWD\target\release\gallery.exe")
        $start.UseShellExecute = $false
        $start.RedirectStandardError = $true
        $start.ArgumentList.Add($Directory)
        foreach ($arg in $options.Split(' ', [StringSplitOptions]::RemoveEmptyEntries)) {
            $start.ArgumentList.Add($arg)
        }
        $start.Environment['LAUNCH_MS'] = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds().ToString()
        $start.Environment['PLAY_FRAMES'] = "$Frames"
        $start.Environment['PLAY_CYCLES'] = "$Cycles"
        $start.Environment['PLAY_RING'] = "$Ring"
        $start.Environment['PLAY_COPY'] = [int]$Copy.IsPresent
        $start.Environment['PLAY_SOFT'] = [int]$Software.IsPresent
        $start.Environment['PLAY_PAUSE'] = [int]$Pause.IsPresent
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $p = [Diagnostics.Process]::Start($start)
        $output = $p.StandardError.ReadToEndAsync()
        $prefix = "pid_$($p.Id)_*"
        $peak = $vram = $samples = $lastWs = $lastVram = 0
        $gpu = @{ '3D'=0.0; VideoDecode=0.0; Copy=0.0 }
        $counters = @()
        while (!$p.WaitForExit(200)) {
            $p.Refresh()
            if ($p.HasExited) { break }
            $peak = [Math]::Max([long]$peak, $p.PeakWorkingSet64)

            if (!$counters.Count) {
                foreach ($id in ($engine.GetInstanceNames() -like $prefix)) {
                    if (!$gpu.ContainsKey(($id -split "engtype_")[-1])) { continue }
                    $counters += [Diagnostics.PerformanceCounter]::new('GPU Engine','Utilization Percentage',$id)
                }
                $mem = $memory.GetInstanceNames() -like $prefix
            }
            try {
                $usage = 0
                foreach ($id in $mem) {
                    $counter = [Diagnostics.PerformanceCounter]::new('GPU Process Memory','Dedicated Usage',$id)
                    $usage += $counter.RawValue
                    $counter.Dispose()
                }
                if ($usage -gt 0) { $lastVram = $usage; $lastWs = $p.WorkingSet64 }
                $vram = [Math]::Max([long]$vram, [long]$usage)
                foreach ($counter in $counters) {
                    try { $gpu[($counter.InstanceName -split "engtype_")[-1]] += $counter.NextValue() }
                    catch [InvalidOperationException] { continue }
                }
                if ($counters.Count) { $samples++ }
            } catch [InvalidOperationException] { continue }
        }
        foreach ($counter in $counters) { $counter.Dispose() }
        $wall = $watch.ElapsedMilliseconds
        $cpu = $p.TotalProcessorTime.TotalMilliseconds
        $output.Result.TrimEnd()
        if ($p.ExitCode) { throw "Gallery failed ($($p.ExitCode))" }
        'wall_ms={0} peak_ws_MiB={1:F0} peak_vram_MiB={2:F0} cpu_pct={3:F2} gpu_3d_pct={4:F2} samples={5} decode_pct={6:F2} copy_pct={7:F2}' -f $wall,($peak/1MB),($vram/1MB),($cpu*100/$wall/[Environment]::ProcessorCount),($gpu['3D']/[Math]::Max(1,$samples-1)),$samples,($gpu.VideoDecode/[Math]::Max(1,$samples-1)),($gpu.Copy/[Math]::Max(1,$samples-1))
        if ([int]$env:VIEW_MS -gt 0 -and $output.Result -notmatch 'redraw=[1-9]') {
            throw 'No VR redraws recorded'
        }
        if ($Frames) {
            'restored_ws_MiB={0:F0} restored_vram_MiB={1:F0}' -f ($lastWs/1MB),($lastVram/1MB)
            if ($output.Result -notmatch 'preview_restored=true' -or
                $output.Result -match 'first_ps_invocations=0' -or
                ($Frames -gt 0 -and [regex]::Matches($output.Result,"submitted=$Frames ").Count -ne $Cycles)) {
                throw 'Incomplete playback, missing draw or preview restoration failure'
            }
        }
        if ($Frames -and ([regex]::Matches($output.Result,'submitted=').Count -ne $Cycles -or $output.Result -match 'pts_error_ticks=(?!0 )')) {
            throw 'Playback cycle count or starting timestamp mismatch'
        }
        if ([int]$env:SEEK_COUNT -gt 0 -and $Frames -eq -1) {
            $jumps = [regex]::Matches($output.Result, 'jump_us=(\d+) error_us=(-?\d+)')
            if (!$jumps.Count -and $env:SEEK_EXIT -eq '1' -and $output.Result -match 'preview_restored=true') {
                Write-Output "requests=$env:SEEK_COUNT presented=0 stopped_during_seek=true"
                $p.Dispose()
                continue
            }
            if (!$jumps.Count -or ($env:SEEK_EXIT -eq '0' -and $output.Result -notmatch 'resume_frame_us=')) {
                throw 'No seek presentation or missing resume'
            }
            $times = @($jumps | ForEach-Object { [long]$_.Groups[1].Value } | Sort-Object)
            $errors = @($jumps | ForEach-Object { [Math]::Abs([long]$_.Groups[2].Value) } | Sort-Object)
            $n = $times.Count
            'requests={0} presented={1} p50_us={2} p95_us={3} p99_us={4} max_us={5} abs_error_p95_us={6}' -f $env:SEEK_COUNT,$n,$times[[Math]::Floor($n*.50)],$times[[Math]::Floor($n*.95)],$times[[Math]::Floor($n*.99)],$times[-1],$errors[[Math]::Floor($n*.95)]
        }
        $p.Dispose()
    }
}
