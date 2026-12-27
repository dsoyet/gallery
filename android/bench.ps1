param(
    [ValidateSet('gallery','scroll','rotation','matrix','samplers','stress','seek','view','soak','generate')]
    [string]$Mode='gallery',
    [int]$Seconds=1800,
    [int]$Rounds=3,
    [ValidateSet(120,144)][int]$Hz=144,
    [switch]$Uncached
)
$ErrorActionPreference='Stop'
$PSNativeCommandUseErrorActionPreference=$true
$dir='target/android-fixtures'
$package='local.gallery'
$activity="$package/.Gallery"
$remote="/sdcard/Android/data/$package/files/fixtures"
New-Item -ItemType Directory -Force $dir | Out-Null
function Assert-GalleryForeground {
    if(!(adb shell dumpsys window | Select-String 'mCurrentFocus=.*local.gallery/')){throw 'Gallery not in foreground'}
}
function Start-GalleryFixture([string]$Options) {
    adb shell "am start -S -W -n $activity --ez bench true $Options"
    Start-Sleep -Milliseconds 900
    Assert-GalleryForeground
    $script:appId=adb shell pidof $package
}
function Read-GalleryLog {
    adb logcat -d --pid=$appId -s GalleryBench
}
function Invoke-GalleryInput([string]$Actions){
    Assert-GalleryForeground
    adb shell $Actions
}
function Show-GalleryIntervals([string]$Field,[string[]]$Lines) {
    $values=@($Lines | ForEach-Object { if($_ -match "$Field=(\d+)"){[long]$Matches[1]} } | Sort-Object)
    if(!$values.Count){throw "No samples for $Field"}
    "$Field n=$($values.Count) p50=$($values[[Math]::Ceiling($values.Count*.50)-1]) p95=$($values[[Math]::Ceiling($values.Count*.95)-1]) p99=$($values[[Math]::Ceiling($values.Count*.99)-1])"
}
if($Mode -in 'scroll','rotation'){
    $clips='target/feed-fixtures'
    New-Item -ItemType Directory -Force $clips | Out-Null
    foreach($size in '1280x720','720x1280','1024x768','1440x720'){
        if(!(Test-Path "target/$size.mp4")){
            ffmpeg -v error -nostdin -f lavfi -i "testsrc2=s=$size`:r=5" -t 10 -g 5 -preset ultrafast -crf 35 -c:v libx264 "target/$size.mp4"
        }
    }
    if(!(Test-Path target/rotate90.mp4)){
        ffmpeg -v error -nostdin -display_rotation:v:0 90 -i target/1280x720.mp4 -c copy target/rotate90.mp4
    }
    foreach($i in 0..47){
        $src=@('1280x720','1024x768','rotate90','1440x720','720x1280','1280x720')[$i%6]
        Copy-Item "target/$src.mp4" ("$clips/feed{0:00}.mp4" -f $i)
    }
    Start-GalleryFixture '--es prefix __init__'
    adb push --sync "$clips/." "$remote/"
    Start-GalleryFixture "--es prefix feed --ei hz $Hz"
    Read-GalleryLog | Select-String 'tile=0 |feed_complete'
    if($Mode -eq 'scroll'){
        $drag=Start-ThreadJob {
            adb shell 'for x in $(seq 1 11); do dumpsys window | grep "mCurrentFocus=.*local.gallery/" >/dev/null || exit 1; input swipe 630 2440 630 320 1500; input swipe 630 320 630 2440 1500; done'
            if($LASTEXITCODE){throw 'Scroll injection failed'}
        }
        Start-Sleep 1
        "Requested $Hz Hz"
        adb shell dumpsys display | Select-String 'DisplayDeviceInfo.*renderFrameRate' | ForEach-Object {$_.Line.Substring(0,150)}
        & "$PSScriptRoot/present.ps1" -Seconds 30
        $drag | Receive-Job -Wait -AutoRemoveJob
    }else{
        Invoke-GalleryInput 'input swipe 640 2100 640 1450 700; sleep 2'
        foreach($i in 1..$Rounds){
            Invoke-GalleryInput 'input tap 540 310; sleep .8; input keyevent BACK; sleep .8'
        }
        $log=Read-GalleryLog
        foreach($state in 'true','false'){
            $turns=@($log -match "preview=$state turn_us")
            if($turns.Count -ne $Rounds){throw "Missing transitions for $state"}
            "preview=$state"
            Show-GalleryIntervals 'turn_us' $turns
        }
        $anchors=@($log | ForEach-Object {if($_ -match '(rotate=\d+|preview=false turn_us=\d+) (anchor=\d+ offset=\d+)'){$Matches[2]}} | Sort-Object -Unique)
        if($anchors.Count -ne 1){throw 'Scroll anchor changed'}
        $anchors
    }
    adb shell dumpsys meminfo local.gallery | Select-String 'Graphics:|TOTAL PSS'
    return
}
foreach($case in @('b 3840x2160 hevc 30','c 3840x2160 av1 30','d 6144x3072 hevc 30','e 7680x4320 hevc 30','f 7680x3840 hevc 60','g 1920x1080 h264 30')){
    $name,$size,$codec,$rate=$case.Split(' ')
    $file="$dir/$name.mp4"
    if(Test-Path $file){continue}
    $format=if($name -eq 'e'){'p010le'}else{'nv12'}
    ffmpeg -loglevel error -nostdin -f lavfi -i "testsrc2=s=640x320:r=$rate" -vf "scale=$size,format=$format" -t 6 -c:v "${codec}_nvenc" -preset p1 -b:v 12M -g $rate $file
}
if(!(Test-Path "$dir/seek.mp4")){
    ffmpeg -loglevel error -nostdin -f lavfi -i testsrc2=s=320x180:r=15 -f lavfi -i anullsrc=r=48000:cl=stereo -t 245 -c:v libx264 -preset veryfast -g 15 -c:a aac "$dir/seek.mp4"
}
if(!(Test-Path "$dir/alt-av1.mp4")){
    ffmpeg -loglevel error -nostdin -f lavfi -i testsrc2=s=640x320:r=30 -vf scale=3840x2160 -t 6 -c:v libsvtav1 -preset 12 -crf 38 -g 30 "$dir/alt-av1.mp4"
}
if($Mode -eq 'generate'){return}
Start-GalleryFixture '--es prefix __init__'
adb push --sync "$dir/." "$remote/"
switch($Mode){
    gallery {
        Start-GalleryFixture '--ez animated true'
        Start-Sleep 8
        Read-GalleryLog
        adb shell dumpsys meminfo local.gallery
    }
    samplers {
        foreach($round in 1..$Rounds){
            foreach($sampler in 'hardware','software','system'){
                "round=$round sampler=$sampler"
                Start-GalleryFixture "--es prefix g.mp4 --ez animated true --es sampler $sampler"
                Start-Sleep 2
                Read-GalleryLog | Select-String 'tile=|fallback|sampler='
            }
        }
    }
    matrix {
        foreach($backend in 'false','true'){
            foreach($clip in 'g','b','c','alt-av1','d','e','f'){
                "gles=$backend clip=$clip"
                Start-GalleryFixture "--es prefix $clip.mp4 --ez gles $backend --ez loop true"
                Start-Sleep 1
                Invoke-GalleryInput 'input tap 450 320; sleep .8; input tap 1000 500; sleep 5'
                adb shell dumpsys media.player | Select-String 'decoder\(c2|numFramesTotal'
                Read-GalleryLog | Select-String 'first_|window_ms|gpu_pass|import |AHB|Switching|failed|fallback|tile=0 |sampler='
            }
        }
    }
    { $_ -in 'stress','seek' } {
        $guard='dumpsys window | grep "mCurrentFocus=.*local.gallery/" >/dev/null || exit 1'
        if($Mode -eq 'stress'){
            Start-GalleryFixture ("--es prefix seek.mp4 --ez uncached "+$Uncached.IsPresent.ToString().ToLowerInvariant())
            Invoke-GalleryInput 'input tap 450 320; sleep .8'
            $repeat='for x in $(seq 1 10); do '+$guard+'; input tap 1300 600; sleep .55; '+$guard+'; input keyevent BACK; sleep .18; done'
            $cycles=@(foreach($i in 1..10){Invoke-GalleryInput $repeat;Read-GalleryLog}) | Sort-Object -Unique
            Show-GalleryIntervals 'vk_first_present_ms' $cycles
            if(@($cycles -match 'play_exit').Count -ne 100 -or @($cycles -match 'vk_first_present_ms').Count -ne 100){throw 'Playback stress incomplete'}
        }else{
            Start-GalleryFixture ("--es prefix seek.mp4 --ez uncached "+$Uncached.IsPresent.ToString().ToLowerInvariant())
            Invoke-GalleryInput 'input tap 450 320; sleep .8'

        }
        Invoke-GalleryInput 'input tap 1300 600; sleep 1; input tap 1300 600; sleep .5'
        $repeat='for x in $(seq 1 50); do '+$guard+'; input tap 2440 620; sleep .12; input tap 240 620; sleep .12; done'
        $seeks=@(foreach($i in 1..10){Invoke-GalleryInput $repeat;Start-Sleep -Milliseconds 250;Read-GalleryLog}) | Sort-Object -Unique
        $seeks | Set-Content target/android-seek.log
        "cached=$(@($seeks -match 'cached=true').Count)"
        Show-GalleryIntervals 'seek_callback_ms' $seeks
        Show-GalleryIntervals 'next_present_us' $seeks
        if(@($seeks -match 'seek_callback_ms').Count -lt 1000){throw 'Seek stress incomplete'}
        Invoke-GalleryInput 'input keyevent BACK'
        adb shell dumpsys meminfo local.gallery
    }
    view {
        Start-GalleryFixture '--es prefix f.mp4 --ez loop true'
        Invoke-GalleryInput 'input tap 450 320; sleep .8; input tap 1000 500; sleep 2'
        Get-Content android/view.pbtxt -Raw | adb shell 'perfetto --background-wait --txt -c - -o /data/misc/perfetto-traces/gallery-view.pftrace'
        Invoke-GalleryInput 'input swipe 800 520 2000 620 60000'
        Start-Sleep 6
        adb pull /data/misc/perfetto-traces/gallery-view.pftrace target/view.pftrace
        Read-GalleryLog
        if(Test-Path target/trace.exe){target/trace.exe query target/view.pftrace (Get-Content android/display.sql -Raw)}
    }
    soak { & "$PSScriptRoot/soak.ps1" -Seconds $Seconds }
}
