param([int]$Seconds=1800)
$ErrorActionPreference='Stop'
$PSNativeCommandUseErrorActionPreference=$true
adb shell am start -S -W -n local.gallery/.Gallery --ez bench true --es prefix f.mp4 --ez loop true
Start-Sleep 2
function Assert-GalleryForeground {
    if(!(adb shell dumpsys window | Select-String 'mCurrentFocus=.*local.gallery/')){throw 'Gallery not in foreground'}
}
Assert-GalleryForeground
adb shell "input tap 450 320; sleep .8; input tap 1000 500"
Start-Sleep 2
$id=adb shell pidof local.gallery
$timer=[Diagnostics.Stopwatch]::StartNew()
do{
    Assert-GalleryForeground
    if((adb shell pidof local.gallery) -ne $id){throw 'Process changed'}
    $stats=adb shell dumpsys media.player | Select-String 'numFramesTotal|local.gallery/files/fixtures/f.mp4'
    if(!($stats -match 'f.mp4')){throw 'Playback stopped'}
    "elapsed=$($timer.Elapsed.TotalSeconds)"
    $stats.Line
    adb shell dumpsys thermalservice | Select-String "Thermal Status:|mName=CPU,|mName=GPU,"
    adb shell dumpsys battery | Select-String 'temperature|level:'
    adb shell dumpsys meminfo local.gallery | Select-String 'TOTAL PSS|Graphics:'
    adb logcat -d --pid=$id -s GalleryBench | Select-Object -Last 1
    if($timer.Elapsed.TotalSeconds -ge $Seconds){break}
    Start-Sleep -Seconds ([Math]::Min(60,[Math]::Max(1,$Seconds-$timer.Elapsed.TotalSeconds)))
}while($true)
Assert-GalleryForeground
adb shell input keyevent BACK
