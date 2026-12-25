"""Makes the pictures and the short film of the README with the real program and invented content.

Usage: pictures.py editor   <stillpoint.exe> <output folder> <folder of still pictures> <film.mp4>
       pictures.py tray     <folder with a test build> <output folder> <desktop.png>
       pictures.py settings <stillpoint-settings.exe> <output folder>

Runs on a separate, invisible desktop. Input is posted to the program's own windows only; no key is
simulated. The screen, the microphone, and the clipboard are never used, and
nothing is recorded. The three parts can run at the same time. How to prepare the files, and
the small change for the test build of the part tray: README.md in this folder.
"""
import ctypes as C, ctypes.wintypes as W, glob, json, os, shutil, subprocess as sp, sys, time
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True); g=C.WinDLL("gdi32"); H=W.HANDLE; HERE=os.path.dirname(os.path.abspath(__file__))
u.CreateDesktopW.restype=H; u.CreateDesktopW.argtypes=[W.LPCWSTR,C.c_void_p,C.c_void_p,W.DWORD,W.DWORD,C.c_void_p]; u.SetThreadDesktop.argtypes=[H]
ENUM=C.WINFUNCTYPE(W.BOOL,W.HWND,W.LPARAM); u.EnumDesktopWindows.argtypes=[H,ENUM,W.LPARAM]; u.GetClassNameW.argtypes=[W.HWND,W.LPWSTR,C.c_int]
u.PostMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]; u.PrintWindow.argtypes=[W.HWND,W.HDC,W.UINT]; u.GetDC.restype=W.HDC
u.SetWindowPos.argtypes=[W.HWND,W.HWND]+[C.c_int]*4+[W.UINT]; u.GetWindowThreadProcessId.argtypes=u.GetClientRect.argtypes=[W.HWND,C.c_void_p]
for f in (u.IsWindowVisible,u.GetDpiForWindow): f.argtypes=[W.HWND]
g.CreateCompatibleDC.restype=W.HDC; g.CreateCompatibleDC.argtypes=g.DeleteDC.argtypes=[W.HDC]; g.CreateCompatibleBitmap.restype=H; g.CreateCompatibleBitmap.argtypes=[W.HDC,C.c_int,C.c_int]
g.SelectObject.argtypes=[W.HDC,H]; g.DeleteObject.argtypes=[H]; g.GetDIBits.argtypes=[W.HDC,H,W.UINT,W.UINT,C.c_void_p,C.c_void_p,W.UINT]
k.TerminateProcess.argtypes=[H,W.UINT]; k.WaitForSingleObject.argtypes=[H,W.DWORD]
u.SetProcessDpiAwarenessContext(C.c_void_p(-4))
NAME="StillpointPictures%d"%os.getpid(); DESK=u.CreateDesktopW(NAME,None,None,0,0x10000000,None); assert DESK and u.SetThreadDesktop(DESK),C.get_last_error()
os.environ.update(STILLPOINT_TEST_SYNTHETIC_DESKTOP="1",STILLPOINT_TEST_HIDDEN_DESKTOP=NAME)
class SI(C.Structure): _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",C.c_void_p),("i",H),("o",H),("e",H)]
class PI(C.Structure): _fields_=[("p",H),("t",H),("pid",W.DWORD),("tid",W.DWORD)]
started=[]
def start(*cmd):
    si=SI(cb=C.sizeof(SI),desk=NAME); pi=PI(); assert k.CreateProcessW(None,C.create_unicode_buffer(sp.list2cmdline(cmd)),None,None,False,0x08000000,None,None,C.byref(si),C.byref(pi)),C.get_last_error()
    started.append(pi); return pi
def until(f,secs=15):
    end=time.time()+secs
    while time.time()<end:
        if v:=f(): return v
        time.sleep(.04)
    raise SystemExit("gave up waiting; no pictures from this step")
def window(cls=None,pid=None):
    out=[]
    def f(h,_):
        p=W.DWORD(); u.GetWindowThreadProcessId(h,C.byref(p)); b=C.create_unicode_buffer(200); u.GetClassNameW(h,b,200); r=W.RECT(); u.GetClientRect(h,C.byref(r))
        if (cls is None or b.value==cls or b.value.startswith(cls+"-")) and (pid is None or p.value==pid) and u.IsWindowVisible(h) and r.right>40: out.append(h)
        return True
    u.EnumDesktopWindows(DESK,ENUM(f),0); return out[0] if out else None
def picture(h,how=3):
    """The inside of a window as Windows prints it: width, height, BGRX."""
    r=W.RECT(); u.GetClientRect(h,C.byref(r)); w,hh=r.right,r.bottom; dc=u.GetDC(None); m=g.CreateCompatibleDC(dc); b=g.CreateCompatibleBitmap(dc,w,hh); old=g.SelectObject(m,b); u.PrintWindow(h,m,how)
    bi=(C.c_byte*64)(); C.memmove(bi,(C.c_int32*3)(40,w,-hh),12); C.memmove(C.addressof(bi)+12,(C.c_int16*2)(1,32),4)
    buf=C.create_string_buffer(w*hh*4); g.GetDIBits(m,b,0,hh,buf,bi,0); g.SelectObject(m,old); g.DeleteObject(b); g.DeleteDC(m); u.ReleaseDC(None,W.HDC(dc)); return w,hh,buf.raw
def drawn(h): return until(lambda: (lambda p: p if len(set(p[2][::401]))>9 else None)(picture(h,2)),6) # small windows paint a little later
def save(p,name):
    w,h,raw=p; assert len(set(raw[::401]))>4,f"{name}: the picture is empty"
    sp.run(["ffmpeg","-v","error","-y","-f","rawvideo","-pix_fmt","bgr0","-s",f"{w}x{h}","-i","-","-frames:v","1","-pix_fmt","rgb24",os.path.join(OUT,name)],input=raw,check=True); print("     ",name,w,"x",h,flush=True)
at=lambda x,y:(int(y)&0xffff)<<16|(int(x)&0xffff)

def editor(exe,stills,film):
    work=os.path.join(OUT,"work-editor"); shutil.rmtree(work,True); os.makedirs(work); cfg=os.path.join(work,"config.toml"); open(cfg,"w").write('theme = "dark"\nclipboard_enabled = false\ndefault_stroke_width_px = 7.0\ndefault_font_size_px = 36.0\n')
    class Edit:
        W_,H_=2240,1400
        def __init__(s,path,name):
            to=os.path.join(work,name); shutil.copyfile(path,to); pi=start(exe,"--editor","--config",cfg,"--file",to); s.p=pi.p; s.film=None
            s.h=until(lambda: window("StillpointImageEditorClass",pi.pid)); u.SetWindowPos(s.h,None,60,40,s.W_,s.H_,4); time.sleep(1.2); r=W.RECT(); u.GetClientRect(s.h,C.byref(r)); s.w,s.hh=r.right,r.bottom; s.z=u.GetDpiForWindow(s.h)/96
        def post(s,m,w=0,l=0): u.PostMessageW(s.h,m,w,l)
        def tick(s,n=1):
            for _ in range(n if s.film is not None else 0): s.film.append(picture(s.h))
        def key(s,vk): s.post(0x100,vk); s.post(0x101,vk); time.sleep(.12)
        def type(s,text):
            for c in text: s.post(0x102,ord(c)); time.sleep(.03); s.tick()
        def drag(s,a,b,n=14):
            s.post(0x200,0,at(*a)); s.post(0x201,1,at(*a)); time.sleep(.03)
            for i in range(1,n+1):
                t=i/n; t=t*t*(3-2*t); s.post(0x200,1,at(a[0]+(b[0]-a[0])*t,a[1]+(b[1]-a[1])*t)); time.sleep(.03); s.tick()
            s.post(0x202,0,at(*b)); time.sleep(.12); s.tick()
        def click(s,p): s.post(0x200,0,at(*p)); s.post(0x201,1,at(*p)); s.post(0x202,0,at(*p)); time.sleep(.15)
        def close(s): k.TerminateProcess(s.p,0)
    def place(e,size,below):
        """From the invented program's own coordinates to the window's. The picture is found by its white bar."""
        w,h,raw=picture(e.h); row=int(h*.4)*w*4; light=[x for x in range(w) if min(raw[row+x*4:row+x*4+3])>200]; x0,x1=light[0],light[-1]+1
        col=(x0+x1)//2*4; tall=[y for y in range(int(40*e.z),h) if min(raw[y*w*4+col:y*w*4+col+3])>200]; f=(x1-x0)/size; print(f"      picture at {x0},{tall[0]}, scale {f:.3f}"); return lambda x,y:(x0+x*f,tall[0]+y*f)
    A,R,T,N,X,V,ESC,ENTER=0x41,0x52,0x54,0x4E,0x58,0x56,0x1B,0x0D
    def annotate(e,P):
        e.key(X); e.tick(3); e.drag(P(1036,283),P(1226,309)); e.drag(P(1036,339),P(1116,365)); e.tick(3)
        e.key(R); e.drag(P(1030,431),P(1423,501)); e.tick(2)
        e.key(T); e.click(P(300,640)); e.tick(2); e.type("Click here to ship the order"); e.key(ESC); e.tick(3)
        e.key(A); e.drag(P(745,655),P(1018,498)); e.tick(2)
        e.key(N); e.click(P(226,333)); e.tick(3); e.click(P(1030,431)); e.tick(3); e.key(V); e.key(ESC); e.tick(2)
    e=Edit(os.path.join(stills,"03600.png"),"Order 1042.png"); P=place(e,1440,0); e.film=[]; e.tick(8); annotate(e,P); time.sleep(.4); e.tick(16); save(picture(e.h),"editor-image.png")
    w,h,_=e.film[0]; small="scale=960:-1:flags=lanczos,split[a][b];[a]palettegen=max_colors=96:stats_mode=diff[p];[b][p]paletteuse=dither=none:diff_mode=rectangle"
    sp.run(["ffmpeg","-v","error","-y","-f","rawvideo","-pix_fmt","bgr0","-s",f"{w}x{h}","-framerate","12","-i","-","-filter_complex",small,os.path.join(OUT,"annotate.gif")],input=b"".join(f[2] for f in e.film),check=True)
    print("      annotate.gif",len(e.film),"frames",os.path.getsize(os.path.join(OUT,"annotate.gif"))//1024,"KB"); e.close()
    e=Edit(film,"Shipping an order.mp4"); until(lambda: e.hh and time.sleep(2.2) is None); y=e.hh-35*e.z; X=lambda sec: e.w*(222+sec*126.3)/1500 # the film lies between these two edges
    e.click((X(4.4),y)); time.sleep(.5); P=place(e,1440,0)
    e.key(0x58); e.drag(P(1036,283),P(1226,309)); e.drag(P(1036,339),P(1116,365)); e.key(R); e.drag(P(1030,431),P(1423,501)); e.key(A); e.drag(P(860,640),P(1018,498)); e.key(V); e.key(ESC); time.sleep(.3); save(picture(e.h),"editor-video-marks.png")
    y=e.hh-int(os.environ.get("FILM","35"))*e.z; e.drag((X(.45),y),(X(1.55),y)); time.sleep(.3); save(picture(e.h),"editor-video-chosen.png"); e.key(0x2E); time.sleep(.3); e.click((X(4.6),y)); time.sleep(.6); save(picture(e.h),"editor-video.png"); e.close()

def tray(app,screen):
    os.environ["STILLPOINT_PICTURE"]=screen
    run=os.path.join(OUT,"work-tray"); shutil.rmtree(run,True); saved=os.path.join(run,"saved"); os.makedirs(os.path.join(run,"data")); os.makedirs(saved)
    for f in ("stillpoint.exe","stillpoint-settings.exe"): shutil.copy(os.path.join(app,f),run)
    open(os.path.join(run,"portable.txt"),"w").close()
    open(os.path.join(run,"data","config.toml"),"w").write('theme = "dark"\nquick_capture_hotkey = "Ctrl+Shift+F9"\nannotate_capture_hotkey = "Ctrl+Shift+F10"\nrecord_hotkey = "Ctrl+Shift+F11"\nclipboard_enabled = false\nauto_save_enabled = true\nsave_directory = %s\n'%json.dumps(saved))
    key=lambda h,vk:(u.PostMessageW(h,0x100,vk,0),time.sleep(.2)); FLY,OVER="StillpointThemedTrayFlyoutClass","StillpointStage2OverlayClass"
    def region(o,a,b):
        u.PostMessageW(o,0x200,0,at(*a)); u.PostMessageW(o,0x201,1,at(*a))
        for i in range(1,9): u.PostMessageW(o,0x200,1,at(a[0]+(b[0]-a[0])*i/8,a[1]+(b[1]-a[1])*i/8)); time.sleep(.03)
    A,B=(1120,220),(4000,1940) # the invented program in desktop.png
    try:
        pi=start(os.path.join(run,"stillpoint.exe")); u.FindWindowW.restype=W.HWND; T=until(lambda: u.FindWindowW("StillpointTrayHostClass-recording-dev",None)); time.sleep(1)
        def overlay(id): u.PostMessageW(T,0x312,id,0); o=until(lambda: window(OVER)); time.sleep(.7); return o
        o=overlay(1); region(o,A,B); time.sleep(.3); save(picture(o),"select-region.png"); u.PostMessageW(o,0x202,0,at(*B)); until(lambda: glob.glob(os.path.join(saved,"*.png"))); time.sleep(1)
        o=overlay(2); region(o,A,B); u.PostMessageW(o,0x202,0,at(*B)); time.sleep(.6); save(picture(o),"annotate-in-place.png"); key(o,0x1B); key(o,0x1B); key(o,0x1B); time.sleep(.8)
        u.PostMessageW(T,0x8001,0,0x205); h=until(lambda: window(FLY)); time.sleep(.5); save(drawn(h),"flyout.png"); key(h,0x1B); time.sleep(.3)
        o=overlay(5); region(o,A,B); u.PostMessageW(o,0x202,0,at(*B)); time.sleep(2.5); save(picture(o),"select-to-record.png"); key(o,0x1B); key(o,0x1B); time.sleep(.5)
        # The bar, frame, and flyout during a recording are left out of every capture, so there is no picture of them.
    finally:
        if T:=u.FindWindowW("StillpointTrayHostClass-recording-dev",None): u.PostMessageW(T,0x10,0,0); k.WaitForSingleObject(pi.p,5000)

def settings(exe):
    cfg=os.path.join(OUT,"settings.toml"); open(cfg,"w").write('theme = "light"\nrecord_hotkey = "Ctrl+Shift+F11"\n'); pi=start(exe,"--config",cfg); h=until(lambda: window(pid=pi.pid)); time.sleep(1.2); z=u.GetDpiForWindow(h)/96
    for name,i in (("settings-recording",2),): # not Hotkeys: it names programs that run on this computer
        p=at(80*z,(74+18+i*40)*z)
        for m,w in ((0x200,0),(0x201,1),(0x202,0)): u.PostMessageW(h,m,w,p); time.sleep(.05)
        u.PostMessageW(h,0x200,0,at(191*z,300*z)); time.sleep(.6); save(picture(h),name+".png")

part=sys.argv[1]; OUT=os.path.abspath(sys.argv[3]); os.makedirs(OUT,exist_ok=True)
try: dict(editor=editor,tray=tray,settings=settings)[part](os.path.abspath(sys.argv[2]),*map(os.path.abspath,sys.argv[4:]))
finally:
    for pi in started: k.TerminateProcess(pi.p,0)
