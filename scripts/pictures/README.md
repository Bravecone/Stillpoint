# Pictures for the public pages

They show the real program with invented content, on an invisible desktop. Nothing here reads the real screen, the clipboard, or a sound device. Needs Node, Python, ffmpeg, and Edge or Chrome. `$w` is a new empty folder.

```powershell
node frames.mjs $w\still 1.5 3.6                         # the invented shop program as a picture
node frames.mjs $w\film 1.3333333 0,0.0333,…,7.9667      # 240 frames; split them over several runs at once
cmd /c "copy /b $w\film\*.png $w\film.bin"
ffmpeg -f image2pipe -framerate 30 -c:v png -i $w\film.bin -vf crop=1920:1146:0:0 -crf 14 -pix_fmt yuv420p $w\film.mp4
python pictures.py editor <release stillpoint.exe> $w\out $w\still $w\film.mp4
```

**Tray and selection** need a test build, because only one ordinary Stillpoint can run, and because the selection follows the real mouse. In a separate clone, never in this folder:

```powershell
git apply scripts\pictures\test-build.patch
$env:STILLPOINT_CHANNEL = 'recording-dev'; cargo build --release --locked
python pictures.py tray <folder of that build> $w\out $w\desktop.png
python pictures.py settings <stillpoint-settings.exe of that build> $w\out
```

`desktop.png` has exactly the size of the screen. The demo picture at scale 2 lies on it at 1120, 220.

**Before using a picture, look at it.** Settings → Hotkeys names other programs that run on this computer, so it is left out. The bar, the frame, and the tray menu during a recording cannot be photographed, because Stillpoint hides them from every capture.
