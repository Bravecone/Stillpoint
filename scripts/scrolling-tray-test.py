"""A scrolling capture from the tray to the editor, without touching the user's desktop.

Usage: scrolling-tray-test.py <stillpoint.exe> <new folder>

Everything runs on a separate, invisible desktop: a copy of the program with its own settings, and
a window with an invented page that covers this desktop. The screen is never read, no key is sent
to it, the pointer stays where it is, and the clipboard is switched off. The saved picture has to
be the invented page, pixel by pixel. Needs ffmpeg.
"""
import ctypes as C, ctypes.wintypes as W, glob, json, os, random, shutil, subprocess as sp, sys, time
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True); g=C.WinDLL("gdi32")
def sig(f,r,*t): f.restype=r; f.argtypes=list(t)
P,N=C.c_void_p,C.c_ssize_t
WNDPROC=C.WINFUNCTYPE(N,W.HWND,W.UINT,C.c_size_t,N)
class WC(C.Structure): _fields_=[("style",W.UINT),("proc",WNDPROC),("ce",C.c_int),("we",C.c_int),("inst",P),("icon",P),("cur",P),("bg",P),("menu",W.LPCWSTR),("name",W.LPCWSTR)]
class PS(C.Structure): _fields_=[("dc",W.HDC),("erase",W.BOOL),("r",W.RECT),("a",W.BOOL),("b",W.BOOL),("c",C.c_byte*32)]
class SI(C.Structure): _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",P),("i",W.HANDLE),("o",W.HANDLE),("e",W.HANDLE)]
class PI(C.Structure): _fields_=[("p",W.HANDLE),("t",W.HANDLE),("pid",W.DWORD),("tid",W.DWORD)]
sig(u.CreateDesktopW,W.HANDLE,W.LPCWSTR,P,P,W.DWORD,W.DWORD,P); sig(u.SetThreadDesktop,W.BOOL,W.HANDLE); sig(u.FindWindowW,W.HWND,W.LPCWSTR,W.LPCWSTR); sig(u.IsWindowVisible,W.BOOL,W.HWND)
sig(u.PostMessageW,W.BOOL,W.HWND,W.UINT,C.c_size_t,N); sig(u.SendMessageW,N,W.HWND,W.UINT,C.c_size_t,N); sig(u.DefWindowProcW,N,W.HWND,W.UINT,C.c_size_t,N); sig(u.GetWindowRect,W.BOOL,W.HWND,P)
sig(u.CreateWindowExW,W.HWND,W.DWORD,W.LPCWSTR,W.LPCWSTR,W.DWORD,C.c_int,C.c_int,C.c_int,C.c_int,W.HWND,P,P,P); sig(u.BeginPaint,W.HDC,W.HWND,P); sig(u.EndPaint,W.BOOL,W.HWND,P); sig(u.InvalidateRect,W.BOOL,W.HWND,P,W.BOOL)
sig(u.GetWindowTextW,C.c_int,W.HWND,W.LPWSTR,C.c_int); sig(u.GetWindowThreadProcessId,W.DWORD,W.HWND,P); sig(u.GetWindowDisplayAffinity,W.BOOL,W.HWND,P); sig(u.PrintWindow,W.BOOL,W.HWND,W.HDC,W.UINT); sig(u.GetDC,W.HDC,W.HWND)
sig(g.SetDIBitsToDevice,C.c_int,W.HDC,C.c_int,C.c_int,W.DWORD,W.DWORD,C.c_int,C.c_int,W.UINT,W.UINT,P,P,W.UINT); sig(g.CreateCompatibleDC,W.HDC,W.HDC); sig(g.CreateCompatibleBitmap,W.HANDLE,W.HDC,C.c_int,C.c_int); sig(g.SelectObject,W.HANDLE,W.HDC,W.HANDLE)
sig(g.GetDIBits,C.c_int,W.HDC,W.HANDLE,W.UINT,W.UINT,P,P,W.UINT); sig(k.TerminateProcess,W.BOOL,W.HANDLE,W.UINT); sig(k.OpenProcess,W.HANDLE,W.DWORD,W.BOOL,W.DWORD); sig(k.WaitForSingleObject,W.DWORD,W.HANDLE,W.DWORD)
u.SetProcessDpiAwarenessContext(P(-4))
MORE=2500
def page(w,h):
    """Lines of grey blocks, different everywhere."""
    r=random.Random(7); empty=bytes([250])*w; out=bytearray(empty*10)
    while len(out)<(h-40)*w:
        row=bytearray(empty); x=20; end=w*r.uniform(.3,1)-60
        while x<end:
            wide=r.randrange(4,50); row[x:x+wide]=bytes([r.randrange(20,200)])*wide; x+=wide+r.randrange(4,16)
        out+=row*r.randrange(10,30)+empty*r.randrange(6,20)
    return bytearray(out+empty*(h-len(out)//w))

def scene(desk):
    """The invented page in a window of its own process."""
    d=u.OpenDesktopW; sig(d,W.HANDLE,W.LPCWSTR,W.DWORD,W.BOOL,W.DWORD); assert u.SetThreadDesktop(d(desk,0,False,0x10000000)),C.get_last_error()
    x,y,w,h=[u.GetSystemMetrics(i) for i in (76,77,78,79)]; w-=w%4; content=page(w,h+MORE); first=C.addressof(C.c_char.from_buffer(content)); at=[0]
    info=(C.c_int32*(10+256))(); info[0:3]=[40,w,-h]; info[3]=1|(8<<16)
    for i in range(256): info[10+i]=i*0x010101
    def proc(hw,m,wp,lp):
        if m==0x0F:
            ps=PS(); dc=u.BeginPaint(hw,C.byref(ps))
            g.SetDIBitsToDevice(dc,0,0,w,h,0,0,0,h,P(first+at[0]*w),info,0); u.EndPaint(hw,C.byref(ps)); return 0
        if m==0x20A:
            at[0]=min(max(at[0]-C.c_int16(wp>>16).value*100//120,0),MORE); u.InvalidateRect(hw,None,False); return 0
        if m==0x14: return 1
        if m==0x8001: return at[0]
        if m==0x10: u.PostQuitMessage(0); return 0
        return u.DefWindowProcW(hw,m,wp,lp)
    keep=WNDPROC(proc); u.RegisterClassW(C.byref(WC(proc=keep,name="ScrollingTestPage")))
    hw=u.CreateWindowExW(0,"ScrollingTestPage","Invented page",0x90000000,x,y,w,h,None,None,None,None); print(int(hw),flush=True)
    m=W.MSG()
    while u.GetMessageW(C.byref(m),None,0,0)>0: u.DispatchMessageW(C.byref(m))
if sys.argv[1]=="scene": scene(sys.argv[2]); sys.exit()

EXE,OUT=[os.path.abspath(a) for a in sys.argv[1:3]]; RUN,SAVE=os.path.join(OUT,"run"),os.path.join(OUT,"saved"); DATA=os.path.join(RUN,"data"); os.makedirs(DATA); os.makedirs(SAVE)
assert b"STILLPOINT_TEST_SYNTHETIC_DESKTOP" in open(EXE,"rb").read(),"this build would capture the real screen"
APP=shutil.copy(EXE,RUN); open(os.path.join(RUN,"portable.txt"),"w").close()
with open(os.path.join(DATA,"config.toml"),"w") as f:
    f.write('quick_capture_hotkey = "Ctrl+Alt+Shift+F9"\nannotate_capture_hotkey = "Ctrl+Alt+Shift+F10"\nscrolling_hotkey = "Ctrl+Alt+Shift+F11"\nclipboard_enabled = false\nauto_save_enabled = true\nsave_directory = %s\n'%json.dumps(SAVE))
NAME="StillpointScroll%d"%os.getpid(); DESK=u.CreateDesktopW(NAME,None,None,0,0x10000000,None); assert DESK and u.SetThreadDesktop(DESK),C.get_last_error()
os.environ.update(STILLPOINT_TEST_SYNTHETIC_DESKTOP="1",STILLPOINT_TEST_HIDDEN_DESKTOP=NAME)
def start():
    si=SI(cb=C.sizeof(SI),desk=NAME); pi=PI(); assert k.CreateProcessW(APP,None,None,None,False,0x08000000,None,None,C.byref(si),C.byref(pi)),C.get_last_error(); return pi
def alive(pi): return k.WaitForSingleObject(pi.p,0)==258
def until(f,secs=10):
    end=time.time()+secs
    while time.time()<end:
        v=f()
        if v: return v
        time.sleep(.03)
def seen(cls,secs=10): return until(lambda: (lambda h: h if h and u.IsWindowVisible(h) else None)(u.FindWindowW(cls,None)),secs)
def gone(cls,secs=10): return until(lambda: not u.FindWindowW(cls,None),secs)
def text(h): b=C.create_unicode_buffer(300); u.GetWindowTextW(h,b,300); return b.value
def excluded(h): v=W.DWORD(); return bool(u.GetWindowDisplayAffinity(h,C.byref(v))) and v.value==0x11
def memory(pi): m=(C.c_size_t*10)(80); k.K32GetProcessMemoryInfo(pi.p,m,80); return round(m[9]/1e6,1)
def shot(h,name):
    r=W.RECT(); u.GetWindowRect(h,C.byref(r)); w,hh=r.right-r.left,r.bottom-r.top; dc=u.GetDC(None); m=g.CreateCompatibleDC(dc); b=g.CreateCompatibleBitmap(dc,w,hh); g.SelectObject(m,b); u.PrintWindow(h,m,2)
    bi=(C.c_int32*16)(40,w,-hh,1|(32<<16)); buf=C.create_string_buffer(w*hh*4); g.GetDIBits(m,b,0,hh,buf,bi,0)
    sp.run(["ffmpeg","-v","error","-y","-f","rawvideo","-pix_fmt","bgr0","-s",f"{w}x{hh}","-i","-","-frames:v","1",os.path.join(OUT,name+".png")],input=buf.raw)
def files(): return sorted(glob.glob(os.path.join(SAVE,"*")))
def cache(): return [f for f in glob.glob(os.path.join(DATA,"**","*"),recursive=True) if os.path.isfile(f) and "scroll" in os.path.basename(f).lower()]
def status():
    try: return json.load(open(os.path.join(DATA,"runtime_status.json"),encoding="utf-8"))
    except (OSError,ValueError): return {}
results=[]
def check(name,ok,detail=""): results.append(bool(ok)); print(("ok    " if ok else "FAIL  ")+name+(f"   {detail}" if detail!="" else ""),flush=True)

HOTKEY,MENU,CLOSE,DOWN,UP,KEY=0x312,0x111,0x10,0x201,0x202,0x100; SCROLLING,MONITOR=1023,1004
OVER,BAR,TOAST,EDITOR="StillpointStage2OverlayClass","StillpointScrollingBarClass","StillpointCaptureToastClass","StillpointImageEditorClass"
def select(way):
    """Starts from the menu or by shortcut and clicks the window under the pointer."""
    u.PostMessageW(T,*((MENU,SCROLLING,0) if way=="menu" else (HOTKEY,7,0))); o=seen(OVER)
    if not o: return None
    time.sleep(.4); u.PostMessageW(o,0x200,0,0); u.PostMessageW(o,DOWN,1,0); time.sleep(.1); u.PostMessageW(o,UP,0,0); return seen(BAR)
def press(b,x):
    r=W.RECT(); u.GetWindowRect(b,C.byref(r)); z=(r.right-r.left)/480; u.PostMessageW(b,UP,0,int(24*z)<<16|int(x*z))
def back(): return u.SendMessageW(PAGE,0x8001,0,0)==0
tray=None; page_=sp.Popen([sys.executable,os.path.abspath(__file__),"scene",NAME],stdout=sp.PIPE,text=True)
try:
    PAGE=int(page_.stdout.readline()); w,h=u.GetSystemMetrics(78)//4*4,u.GetSystemMetrics(79); want=page(w,h+MORE)
    left=os.path.join(DATA,"cache","handoff","scroll_1_1.png"); os.makedirs(os.path.dirname(left)); open(left,"w").close()
    tray=start(); T=until(lambda: next((x for x in (u.FindWindowW(c,None) for c in ("StillpointTrayHostClass","StillpointTrayHostClass-dev")) if x),None)); check("the tray host runs on the hidden desktop",T and until(lambda: status().get("tray_pid")==tray.pid)); check("it removes what a crash has left",not os.path.exists(left)); time.sleep(1); idle=memory(tray)
    s=status()["scrolling"]; check("the shortcut is held",s["state"]["kind"]=="registered_by_stillpoint",s["normalized_display"])

    u.PostMessageW(T,HOTKEY,7,0); o=seen(OVER); time.sleep(.4); o and shot(o,"selection"); u.PostMessageW(o,KEY,0x1B,0); check("Esc in the selection starts nothing",o and gone(OVER) and not u.FindWindowW(BAR,None)); time.sleep(.5)
    b=select("menu"); check("after the selection the controller appears",b and text(b).endswith("ready"),b and text(b)); check("it is left out of captures",b and excluded(b)); shot(b,"controller")
    press(b,456); check("closing it leaves nothing behind",gone(BAR) and not files() and not cache(),cache()); time.sleep(.5)

    b=select("shortcut"); check("the shortcut leads there too",b); u.PostMessageW(T,HOTKEY,7,0); check("pressed again, it starts",until(lambda: "running" in text(b)),text(b)); time.sleep(1.5); shot(b,"running")
    f=until(files,60); check("the result is saved",f,f and os.path.basename(f[0])); time.sleep(.3)
    if f:
        raw=sp.run(["ffmpeg","-v","error","-i",f[0],"-f","rawvideo","-pix_fmt","gray","-"],capture_output=True).stdout; same=raw==bytes(want)
        check("it is the whole page, pixel by pixel",same,(len(raw)//w,h+MORE))
    e=seen(EDITOR); check("it opens in the editor",e,e and text(e)); time.sleep(1); e and shot(e,"editor"); check("a confirmation is shown",seen(TOAST,3)); t=u.FindWindowW(TOAST,None); t and shot(t,"toast")
    check("the page is back where it was, and the controller is gone",gone(BAR) and until(back,3)); u.PostMessageW(e,CLOSE,0,0); gone(EDITOR); time.sleep(.5)

    n=len(files()); b=select("menu"); press(b,392); until(lambda: "running" in text(b)); time.sleep(.8); u.PostMessageW(T,MENU,MONITOR,0); check("a screenshot works in between",until(lambda: len(files())==n+1)); check("the capture goes on meanwhile",u.FindWindowW(BAR,None))
    press(b,440); check("Cancel keeps nothing",gone(BAR) and len(files())==n+1 and not cache(),cache()); check("and scrolls back",until(back,3)); time.sleep(.5)

    b=select("menu"); press(b,392); until(lambda: "running" in text(b)); time.sleep(1.5); pid=W.DWORD(); u.GetWindowThreadProcessId(b,C.byref(pid)); check("it is a process of its own",pid.value!=tray.pid); n=len(files())
    check("meanwhile there is an unfinished file",cache()); k.TerminateProcess(k.OpenProcess(1,False,pid.value),1); check("if it is killed, this is said",until(lambda: "crolling" in json.dumps(status().get("last_failure"))),status().get("last_failure")); check("and the tray goes on, without leftovers",alive(tray) and len(files())==n and not cache(),cache())
    for _ in range(30): u.SendMessageW(PAGE,0x20A,(120*10)<<16,0)
    b=select("menu"); check("the next one works",b); press(b,392); until(lambda: "running" in text(b)); time.sleep(1.2); m1=memory(tray)
    u.PostMessageW(T,CLOSE,0,0); check("Stillpoint is closed meanwhile: both end",until(lambda: not alive(tray)) and gone(BAR)); check("nothing unfinished is left",until(lambda: not cache(),3),cache()); print("      tray memory:",idle,"MB idle,",m1,"MB during the last capture")
finally:
    if tray and alive(tray): k.TerminateProcess(tray.p,1)
    b=u.FindWindowW(BAR,None)
    if b: pid=W.DWORD(); u.GetWindowThreadProcessId(b,C.byref(pid)); k.TerminateProcess(k.OpenProcess(1,False,pid.value),1)
    page_.terminate(); page_.wait(10)
print(f"{sum(results)} of {len(results)} passed"); sys.exit(not all(results))
