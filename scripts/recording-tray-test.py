"""The complete recording flow through the tray, without touching the user's desktop.

Usage: recording-tray-test.py <folder with stillpoint.exe> <recprobe.exe> <output folder>

Everything runs on a separate, invisible desktop. The screen is never read: screenshots show a
colour gradient, and "the screen" being recorded is the probe's own synthetic window (see
SYNTHETIC_DESKTOP_TEST_ENV in stillpoint-core). The clipboard is not used. The microphone is switched
on in the settings; with that variable set, the recorder generates its sound and opens no device.
"""
import ctypes as C, ctypes.wintypes as W, glob, json, os, shutil, subprocess as sp, sys, time
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True); g=C.WinDLL("gdi32")
u.CreateDesktopW.restype=W.HANDLE; u.CreateDesktopW.argtypes=[W.LPCWSTR,C.c_void_p,C.c_void_p,W.DWORD,W.DWORD,C.c_void_p]
u.SetThreadDesktop.argtypes=[W.HANDLE]; u.FindWindowW.restype=W.HWND; u.FindWindowW.argtypes=[W.LPCWSTR,W.LPCWSTR]
u.PostMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]; u.SendMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]
u.GetWindowThreadProcessId.argtypes=[W.HWND,C.c_void_p]; k.OpenProcess.restype=W.HANDLE; u.GetWindowRect.argtypes=[W.HWND,C.c_void_p]; u.IsWindowVisible.argtypes=[W.HWND]; u.PrintWindow.argtypes=[W.HWND,W.HDC,W.UINT]
u.GetDC.restype=W.HDC; g.CreateCompatibleDC.restype=W.HDC; g.CreateCompatibleDC.argtypes=[W.HDC]; g.CreateCompatibleBitmap.restype=W.HANDLE; g.CreateCompatibleBitmap.argtypes=[W.HDC,C.c_int,C.c_int]
g.SelectObject.argtypes=[W.HDC,W.HANDLE]; g.GetDIBits.argtypes=[W.HDC,W.HANDLE,W.UINT,W.UINT,C.c_void_p,C.c_void_p,W.UINT]
u.GetWindowDisplayAffinity.argtypes=[W.HWND,C.c_void_p]
u.SetProcessDpiAwarenessContext(C.c_void_p(-4))
NAME="StillpointTest%d"%os.getpid()
DESK=u.CreateDesktopW(NAME,None,None,0,0x10000000,None)
assert DESK and u.SetThreadDesktop(DESK),C.get_last_error()
class SI(C.Structure):
    _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",C.c_void_p),("i",W.HANDLE),("o",W.HANDLE),("e",W.HANDLE)]
class PI(C.Structure): _fields_=[("p",W.HANDLE),("t",W.HANDLE),("pid",W.DWORD),("tid",W.DWORD)]
def start(exe,*args):
    si=SI(cb=C.sizeof(SI),desk=NAME); pi=PI()
    assert k.CreateProcessW(None,C.create_unicode_buffer(sp.list2cmdline([exe,*args])),None,None,False,0x08000000,None,None,C.byref(si),C.byref(pi)),C.get_last_error()
    return pi
def alive(pi): return k.WaitForSingleObject(W.HANDLE(pi.p),0)==258
def find(cls,title=None,secs=5):
    end=time.time()+secs
    while time.time()<end:
        h=u.FindWindowW(cls,title)
        if h: return h
        time.sleep(.03)
def children(pid):
    """Processes of our own test instance."""
    class E(C.Structure):
        _fields_=[("size",W.DWORD),("u",W.DWORD),("pid",W.DWORD),("heap",C.c_size_t),("mod",W.DWORD),("threads",W.DWORD),("parent",W.DWORD),("pri",C.c_long),("flags",W.DWORD),("name",C.c_wchar*260)]
    k.CreateToolhelp32Snapshot.restype=W.HANDLE; s=k.CreateToolhelp32Snapshot(2,0); e=E(size=C.sizeof(E)); out=[]
    ok=k.Process32FirstW(W.HANDLE(s),C.byref(e))
    while ok:
        if e.parent==pid: out.append(e.pid)
        ok=k.Process32NextW(W.HANDLE(s),C.byref(e))
    k.CloseHandle(W.HANDLE(s)); return out
def memory(pi):
    m=(C.c_size_t*10)(80); k.K32GetProcessMemoryInfo(W.HANDLE(pi.p),m,80); return round(m[9]/1e6,1)
def shot(h,path):
    r=W.RECT(); u.GetWindowRect(h,C.byref(r)); w,hh=r.right-r.left,r.bottom-r.top
    dc=u.GetDC(None); m=g.CreateCompatibleDC(dc); b=g.CreateCompatibleBitmap(dc,w,hh); g.SelectObject(m,b); u.PrintWindow(h,m,2)
    bi=(C.c_byte*64)(); C.memmove(bi,(C.c_int32*3)(40,w,-hh),12); C.memmove(C.addressof(bi)+12,(C.c_int16*2)(1,32),4)
    buf=C.create_string_buffer(w*hh*4); g.GetDIBits(m,b,0,hh,buf,bi,0)
    sp.run(["ffmpeg","-v","error","-y","-f","rawvideo","-pix_fmt","bgr0","-s",f"{w}x{hh}","-i","-","-frames:v","1",path],input=buf.raw); return w,hh,buf.raw
def until(f,secs=8):
    end=time.time()+secs
    while time.time()<end:
        v=f()
        if v: return v
        time.sleep(.04)
def gone(cls,secs=5): return until(lambda: not u.FindWindowW(cls,None),secs)
def excluded(h): v=W.DWORD(); return bool(u.GetWindowDisplayAffinity(h,C.byref(v))) and v.value==0x11
def files(ext): return sorted(glob.glob(os.path.join(SAVE,"*"+ext)))
def new(ext,before,secs=10): return until(lambda: [f for f in files(ext) if f not in before and not any(x in os.path.basename(f) for x in ("recording","finishing"))],secs)
def video(f):
    d=json.loads(sp.run(["ffprobe","-v","error","-count_packets","-show_entries","stream=width,height,nb_read_packets,codec_name:format=duration","-of","json",f],capture_output=True).stdout)
    s=d["streams"][0]; return s["codec_name"],s["width"],s["height"],int(s["nb_read_packets"]),round(float(d["format"]["duration"]),2)
results=[]
def check(name,ok,detail=""): results.append(bool(ok)); print(("ok    " if ok else "FAIL  ")+name+(f"   {detail}" if detail!="" else ""),flush=True)

HOTKEY,MENU,CLOSE,CB=0x312,0x111,0x10,0x8001
OVER,BAR,TOAST="StillpointStage2OverlayClass","StillpointRecordingBarClass","StillpointCaptureToastClass"
APP,PROBE,OUT=[os.path.abspath(a) for a in sys.argv[1:4]]
RUN=os.path.join(OUT,"run"); SAVE=os.path.join(OUT,"saved"); shutil.rmtree(RUN,True); shutil.rmtree(SAVE,True)
os.makedirs(os.path.join(RUN,"data")); os.makedirs(SAVE)
for f in ("stillpoint.exe","stillpoint-settings.exe"): shutil.copy(os.path.join(APP,f),RUN)
open(os.path.join(RUN,"portable.txt"),"w").close()
with open(os.path.join(RUN,"data","config.toml"),"w") as f:
    f.write('quick_capture_hotkey = "Ctrl+Alt+Shift+F9"\nannotate_capture_hotkey = "Ctrl+Alt+Shift+F10"\nclipboard_enabled = false\nauto_save_enabled = true\nrecording_microphone = true\nsave_directory = %s\n' % json.dumps(SAVE))
EXE=os.path.join(RUN,"stillpoint.exe"); NAMES="Stillpoint-test"
W_,H_=u.GetSystemMetrics(0),u.GetSystemMetrics(1)
scene=sp.Popen([PROBE,"scene","--w",str(W_),"--h",str(H_),"--secs","200","--mode","motion"],stdin=sp.PIPE,stdout=sp.PIPE,text=True)
os.environ["STILLPOINT_TEST_SYNTHETIC_DESKTOP"]=scene.stdout.readline().strip()
os.environ["STILLPOINT_TEST_HIDDEN_DESKTOP"]=NAME
tray=None
def key(h,vk): u.PostMessageW(h,0x100,vk,0); time.sleep(.15)
def overlay(): 
    h=until(lambda: (lambda h: h if h and u.IsWindowVisible(h) else None)(u.FindWindowW(OVER,None)),10); time.sleep(.4); return h
FLY="StillpointThemedTrayFlyoutClass"
def flyout(name,*keys):
    """Opens the flyout, presses keys sent to it alone, saves its picture, and closes it again."""
    u.PostMessageW(T,CB,0,0x205); h=until(lambda: (lambda h: h if h and u.IsWindowVisible(h) else None)(u.FindWindowW(FLY,None)),3); time.sleep(.3)
    if not h: return None
    for vk in keys: key(h,vk)
    time.sleep(.2); out=shot(h,os.path.join(OUT,f"flyout-{name}.png")); hidden=excluded(h); key(h,0x1B); return *out,hidden
def colours(p,box=(18,222,102,272)):
    """How many colours the place of the preview has; in units of 1/96 inch."""
    if not p: return 0
    w,h,raw=p[:3]; z=w/304; x0,y0,x1,y1=[int(v*z) for v in box]
    return len({raw[(y*w+x)*4:(y*w+x)*4+3] for y in range(y0,min(y1,h)) for x in range(x0,x1)})
try:
    tray=start(EXE); find_tray=lambda: next((h for h in (u.FindWindowW(c,None) for c in ("StillpointTrayHostClass-recording-dev","StillpointTrayHostClass")) if h),None)
    T=until(find_tray); check("the tray host runs on the hidden desktop",T and alive(tray),f"{memory(tray)} MB"); time.sleep(1)
    st=lambda: json.load(open(os.path.join(RUN,"data","runtime_status.json"),encoding="utf-8"))
    print("      record shortcut:",json.dumps(st().get("record")))
    idle=memory(tray)

    first=flyout("first"); empty=colours(first); q=flyout("drawer",0x28,0x28,0x28,0x0D); check("the flyout opens, and its drawer makes it taller",first and q and q[1]>first[1]*1.5,(first and first[:2],q and q[:2]))
    before=files(".png"); u.PostMessageW(T,MENU,1004,0); new(".png",before); time.sleep(.6); q=flyout("capture"); check("it shows the latest capture",q and q[1]>first[1] and colours(q)>empty+200,(empty,colours(q)))
    t=time.time(); u.PostMessageW(T,HOTKEY,5,0); o=overlay(); check("the shortcut opens the selection",o,f"{round((time.time()-t-.4)*1000)} ms with the capture process still to start")
    key(o,0x1B); check("Esc cancels, nothing is recorded",gone(OVER) and not u.FindWindowW(BAR,None))
    time.sleep(.5)  # the capture process reports back about 0.1 s later; until then a new selection is refused
    t=time.time(); u.PostMessageW(T,HOTKEY,5,0); o=overlay(); print("      second time:",round((time.time()-t-.4)*1000),"ms")
    key(o,0x46); key(o,0x0D); b=find(BAR,None,20); vis=until(lambda: u.IsWindowVisible(b),5)
    check("whole screen + Enter: the control bar appears",b and vis); check("the control bar is left out of captures",excluded(b)); m=find("StillpointRecordingFrameClass","Recording",2); check("a red frame, left out of captures",m and excluded(m))
    time.sleep(2); shot(b,os.path.join(OUT,"bar.png"))
    u.PostMessageW(T,CB,0,0x7B); time.sleep(.2); u.PostMessageW(T,CB,0,0x205); time.sleep(.8)
    menu=u.FindWindowW("StillpointThemedTrayFlyoutClass",None)
    if menu: shot(menu,os.path.join(OUT,"menu-recording.png"))
    check("the tray menu during a recording is left out of captures",menu and u.IsWindowVisible(menu) and excluded(menu)); 
    if menu: key(menu,0x1B)
    before=files(".png"); u.PostMessageW(T,HOTKEY,1,0); o=overlay(); ex=excluded(o); key(o,0x1B); gone(OVER); time.sleep(.5)
    u.PostMessageW(T,MENU,1004,0); p=new(".png",before)
    check("a screenshot during the recording works",p,p and os.path.basename(p[0])); check("the screenshot overlay is left out of the video",ex)
    check("the recording goes on meanwhile",u.IsWindowVisible(b))
    u.PostMessageW(T,MENU,1018,0); time.sleep(.5); check("pause from the tray",json.dumps(st()) and u.IsWindowVisible(b)); shot(b,os.path.join(OUT,"bar-paused.png")); u.PostMessageW(T,MENU,1018,0); time.sleep(1)
    r=flyout("recording"); check("its flyout during a recording cannot be photographed",r and r[3] and not any(any(r[2][i::4]) for i in range(3)),r and r[:2])
    before=files(".mp4"); u.PostMessageW(T,HOTKEY,5,0); v=new(".mp4",before)
    check("the shortcut again stops and saves",v and gone(BAR),v and video(v[0])); time.sleep(.5)
    kinds=sp.run(["ffprobe","-v","error","-show_entries","stream=codec_name","-of","csv=p=0",v[0]],capture_output=True,text=True).stdout.split() if v else []
    check("the microphone chosen in Settings is in the file",kinds==["h264","aac"],kinds)
    kept=open(os.path.join(RUN,"data","config.toml"),encoding="utf-8").read(); check("and the choice stays as it was","recording_microphone = true" in kept and "recording_system_sound = true" not in kept)
    toast=u.FindWindowW(TOAST,None); check("a confirmation is shown",toast and u.IsWindowVisible(toast)); toast and shot(toast,os.path.join(OUT,"toast.png"))
    if v: sp.run(["ffmpeg","-v","error","-y","-ss","1","-i",v[0],"-frames:v","1",os.path.join(OUT,"frame.png")])
    time.sleep(1); q=flyout("video"); check("the flyout shows the recording, no longer left out of captures",q and colours(q)>empty+200 and not q[3],(empty,colours(q)))
    m1=memory(tray)
    for i in range(15): u.PostMessageW(T,CB,0,0x205); until(lambda: u.IsWindowVisible(u.FindWindowW(FLY,None)),3); time.sleep(.1); key(u.FindWindowW(FLY,None),0x1B)
    check("opening the flyout again and again takes no more memory",memory(tray)<m1+.7,(m1,memory(tray)))
    if v: os.rename(v[0],v[0]+".gone"); q=flyout("deleted"); os.rename(v[0]+".gone",v[0]); check("a deleted recording disappears from the flyout",q and q[1]==first[1],(first[:2],q and q[:2]))

    u.PostMessageW(T,MENU,1016,0); o=overlay(); check("repeat last area: preselected, waits for confirmation",o and not u.FindWindowW(BAR,None)); 
    before=files(".mp4"); key(o,0x0D); b=find(BAR,None,20); until(lambda:u.IsWindowVisible(b),5); time.sleep(1.5)
    kids=[c for c in children(tray.pid)]; print("      processes of the tray:",len(kids),"tray memory while recording",memory(tray),"MB")
    # Directly after a recording was saved, the shortcut must work, although the recorder is still exiting.
    opened=0
    for i in range(6):
        time.sleep(.7); before=files(".mp4"); u.PostMessageW(T,HOTKEY,5,0); new(".mp4",before,15); time.sleep(i*.05)
        u.PostMessageW(T,MENU,1016,0); o=until(lambda: (lambda h: h if h and u.IsWindowVisible(h) else None)(u.FindWindowW(OVER,None)),4); opened+=bool(o); time.sleep(.3); key(o,0x0D); b=until(lambda: (lambda h: h if h and u.IsWindowVisible(h) else None)(u.FindWindowW(BAR,None)),20)
    check("a new recording right after the last one",opened==6,f"{opened} of 6"); time.sleep(1.5); before=files(".mp4")
    k.TerminateProcess(W.HANDLE(tray.p),1); v=new(".mp4",before,12)
    check("the tray host is killed: the recording is still saved",v,v and video(v[0])); gone(BAR)
    tray=start(EXE); T=until(find_tray); time.sleep(1)

    before=files(".mp4"); u.PostMessageW(T,MENU,1016,0); o=overlay(); key(o,0x0D); b=find(BAR,None,20); until(lambda:u.IsWindowVisible(b),5); time.sleep(3)
    # The recorder is the child that owns the control bar.
    pid=W.DWORD(); u.GetWindowThreadProcessId(b,C.byref(pid)); assert pid.value in children(tray.pid)
    h=k.OpenProcess(1,False,pid.value); k.TerminateProcess(W.HANDLE(h),1); v=new(".mp4",before,12)
    check("the recorder is killed: recovered by the tray",v,v and video(v[0])); time.sleep(.5); toast=u.FindWindowW(TOAST,None); toast and shot(toast,os.path.join(OUT,"toast-recovered.png"))
    before=files(".mp4"); u.PostMessageW(T,MENU,1016,0); o=overlay(); key(o,0x0D); b=find(BAR,None,20); until(lambda:u.IsWindowVisible(b),5); time.sleep(1.5)
    u.PostMessageW(T,CLOSE,0,0); v=new(".mp4",before,12); check("Stillpoint is closed while recording: saved",v and until(lambda: not alive(tray),8),v and video(v[0]))
    left=[f for f in os.listdir(SAVE) if "recording" in f or "finishing" in f]+[f for f in os.listdir(os.path.join(RUN,"data","cache")) if f.startswith("recording-")]
    check("no unfinished files left",not left,left); print("      tray memory:",idle,"MB idle")
finally:
    if tray and alive(tray):
        for c in children(tray.pid): h=k.OpenProcess(1,False,c); k.TerminateProcess(W.HANDLE(h),1)
        k.TerminateProcess(W.HANDLE(tray.p),1)
    scene.stdin.close(); scene.wait(10)
print(f"{sum(results)} of {len(results)} passed"); sys.exit(not all(results))
