"""The editor's real window: its own title bar, maximizing, drawing, and closing with unsaved work.

Usage: editor-window-test.py <stillpoint.exe> <empty output folder> [recording.mp4]

With a recording, 7 to 9 s long with sound, it is also opened, played, cut, and saved. The file is
made by the ignored test `sample_for_scripts` of stillpoint-record. No sound comes out.

Runs on a separate, invisible desktop with an invented picture and its own settings file. Input is
posted to the editor's window only; no key or click is simulated on any desktop.
"""
import ctypes as C, ctypes.wintypes as W, os, shutil, struct, subprocess as sp, sys, time, zlib
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True); ps=C.WinDLL("psapi"); H=W.HANDLE
u.CreateDesktopW.restype=H; u.CreateDesktopW.argtypes=[W.LPCWSTR,C.c_void_p,C.c_void_p,W.DWORD,W.DWORD,C.c_void_p]; u.SetThreadDesktop.argtypes=[H]
u.FindWindowExW.restype=W.HWND; u.FindWindowExW.argtypes=[W.HWND,W.HWND,W.LPCWSTR,W.LPCWSTR]
u.SendMessageW.argtypes=u.PostMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]; u.SendMessageW.restype=C.c_ssize_t
for f in (u.GetWindowRect,u.GetClientRect,u.ClientToScreen,u.GetWindowThreadProcessId): f.argtypes=[W.HWND,C.c_void_p]
for f in (u.IsZoomed,u.IsIconic,u.GetDpiForWindow): f.argtypes=[W.HWND]
u.GetWindowTextW.argtypes=[W.HWND,W.LPWSTR,C.c_int]; u.GetThreadDesktop.restype=H; u.GetUserObjectInformationW.argtypes=[H,C.c_int,C.c_void_p,W.DWORD,C.c_void_p]
k.WaitForSingleObject.argtypes=[H,W.DWORD]; k.TerminateProcess.argtypes=[H,W.UINT]; k.GetProcessTimes.argtypes=[H]+[C.c_void_p]*4
k.GlobalAlloc.restype=k.GlobalLock.restype=C.c_void_p; k.GlobalAlloc.argtypes=[W.UINT,C.c_size_t]; k.GlobalLock.argtypes=k.GlobalUnlock.argtypes=[C.c_void_p]
u.SetProcessDpiAwarenessContext(C.c_void_p(-4))
NAME="StillpointEditorTest%d"%os.getpid(); DESK=u.CreateDesktopW(NAME,None,None,0,0x10000000,None); assert DESK and u.SetThreadDesktop(DESK),C.get_last_error()
os.environ["STILLPOINT_TEST_SYNTHETIC_DESKTOP"]="1" # no sound device
EXE,OUT=[os.path.abspath(a) for a in sys.argv[1:3]]; os.makedirs(OUT,exist_ok=True); results=[]
def check(name,ok,detail=""): results.append(bool(ok)); print(("ok    " if ok else "FAIL  ")+name+(f"   {detail}" if detail!="" and not ok else ""),flush=True)
def until(f,secs=5):
    end=time.time()+secs
    while time.time()<end:
        v=f()
        if v: return v
        time.sleep(.02)
class SI(C.Structure): _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",C.c_void_p),("i",H),("o",H),("e",H)]
class PI(C.Structure): _fields_=[("p",H),("t",H),("pid",W.DWORD),("tid",W.DWORD)]
def png(path,w,h):
    raw=b"".join(b"\0"+bytes(v for x in range(w) for v in (x*255//w,y*255//h,120)) for y in range(h)); c=lambda t,d: struct.pack(">I",len(d))+t+d+struct.pack(">I",zlib.crc32(t+d))
    open(path,"wb").write(b"\x89PNG\r\n\x1a\n"+c(b"IHDR",struct.pack(">IIBBBBB",w,h,8,2,0,0,0))+c(b"IDAT",zlib.compress(raw))+c(b"IEND",b""))
class Editor:
    def __init__(s,*args):
        si=SI(cb=C.sizeof(SI),desk=NAME); pi=PI(); t=time.time()
        cmd=C.create_unicode_buffer(sp.list2cmdline([EXE,"--editor","--config",os.path.join(OUT,"config.toml"),*args]))
        assert k.CreateProcessW(None,cmd,None,None,False,0x08000000,None,None,C.byref(si),C.byref(pi)),C.get_last_error()
        s.p,s.pid=pi.p,pi.pid; b=C.create_unicode_buffer(200)
        def desktop(): u.GetUserObjectInformationW(u.GetThreadDesktop(pi.tid),2,b,400,None); return b.value
        until(desktop,10) # empty until the process has loaded user32
        if b.value!=NAME: s.kill(); sys.exit(f"not on the test's desktop but on {b.value!r}: stopped")
        s.h=until(lambda: s.find("StillpointImageEditorClass"),20); assert s.h,"no window"; until(lambda: u.IsWindowVisible(s.h)); s.took=time.time()-t
    def find(s,cls):
        h=None
        while h:=u.FindWindowExW(None,h,cls,None):
            pid=W.DWORD(); u.GetWindowThreadProcessId(h,C.byref(pid))
            if pid.value==s.pid: return h
    def title(s): b=C.create_unicode_buffer(300); u.GetWindowTextW(s.h,b,300); return b.value
    def rects(s): w,c,o=W.RECT(),W.RECT(),W.POINT(); u.GetWindowRect(s.h,C.byref(w)); u.GetClientRect(s.h,C.byref(c)); u.ClientToScreen(s.h,C.byref(o)); return (w.left,w.top,w.right,w.bottom),(o.x,o.y,o.x+c.right,o.y+c.bottom)
    def post(s,m,w=0,x=0,y=0): u.PostMessageW(s.h,m,w,(y&0xffff)<<16|(x&0xffff))
    def hit(s,x,y): return u.SendMessageW(s.h,0x84,0,(y&0xffff)<<16|(x&0xffff))
    def press(s,code): _,c=s.rects(); s.post(0xA1,code,c[0],c[1]); s.post(0xA2,code,c[0],c[1])
    def arrow(s,x,y):
        s.post(0x201,1,x-80,y-60)
        for d in range(0,81,8): s.post(0x200,1,x-80+2*d,y-60+d)
        s.post(0x202,0,x+80,y+20)
    def drop(s,path):
        """A file from Explorer: DROPFILES and the path, in memory that Windows passes on."""
        b=struct.pack("<IiiII",20,0,0,0,1)+(path+"\0\0").encode("utf-16-le"); m=k.GlobalAlloc(0x2042,len(b)); C.memmove(k.GlobalLock(m),b,len(b)); k.GlobalUnlock(m); s.post(0x233,m)
    def cpu(s): v=[(W.FILETIME)() for _ in range(4)]; k.GetProcessTimes(s.p,*map(C.byref,v)); return sum(f.dwHighDateTime*2**32+f.dwLowDateTime for f in v[2:])/1e7
    def over(s,secs=5): return k.WaitForSingleObject(s.p,int(secs*1000))==0
    def kill(s): k.TerminateProcess(s.p,1)
HTCAPTION,HTMIN,HTMAX,HTCLOSE,HTTOP=2,8,9,20,12
e=None
try:
    pic2=os.path.join(OUT,"second.png"); png(pic2,500,400); pic=os.path.join(OUT,"invented.png"); png(pic,900,600); before=open(pic,"rb").read()
    e=Editor("--file",pic); w,c=e.rects(); sc=u.GetDpiForWindow(e.h)/96
    print(f"      the window is there after {e.took*1000:.0f} ms"); check("the canvas reaches the top of the window",c[1]==w[1],(w,c))
    check("the title names the file",e.title()=="invented.png — Stillpoint Editor",e.title())
    y=c[1]+int(22*sc); at=lambda d: c[2]-int(d*sc)
    got=[e.hit((c[0]+c[2])//2,y),e.hit(at(23),y),e.hit(at(69),y),e.hit(at(115),y),e.hit((c[0]+c[2])//2,c[1]+1)]
    check("the drawn title bar moves the window and has real buttons",got==[HTCAPTION,HTCLOSE,HTMAX,HTMIN,HTTOP],got)
    e.press(HTMAX); big=until(lambda: u.IsZoomed(e.h)); time.sleep(.2); mw,mc=e.rects(); sw,sh=u.GetSystemMetrics(0),u.GetSystemMetrics(1)
    check("maximized: nothing beyond the edge of the screen",big and mc[0]>=0 and mc[1]>=0 and mc[1]<=2*sc and mc[2]<=sw and mc[3]<=sh and mc[2]-mc[0]>=sw-4,(mw,mc,sw,sh))
    e.press(HTMAX); check("restored to the same place",until(lambda: not u.IsZoomed(e.h)) and until(lambda: e.rects()==(w,c)),(w,c,e.rects()))
    e.press(HTMIN); check("minimized",until(lambda: u.IsIconic(e.h))); e.post(0x112,0xF120); check("and back",until(lambda: not u.IsIconic(e.h) and e.rects()==(w,c)))
    t=e.cpu(); time.sleep(3); used=e.cpu()-t; check("idle: no work",used<.05,used); print(f"      idle: {used*1000:.0f} ms of processor time in 3 s")
    cx,cy=(c[2]-c[0])//2,(c[3]-c[1])//2-int(40*sc)
    e.arrow(cx,cy); check("a drawn arrow marks the title as unsaved",until(lambda: e.title().startswith("• ")),e.title())
    e.drop(pic2); box=until(lambda: e.find("#32770")); check("a dropped picture asks about unsaved work",box and e.title().startswith("• invented.png"),e.title())
    if box: u.PostMessageW(box,0x111,2,0) # Cancel
    check("cancel keeps the picture and its marks",until(lambda: not e.find("#32770")) and e.title().startswith("• invented.png"),e.title())
    e.drop(os.path.join(OUT,"missing.png")); time.sleep(.4); check("an unreadable file does not ask",not e.find("#32770") and e.title().startswith("• invented.png"),e.title())
    e.press(HTCLOSE); box=until(lambda: e.find("#32770")); check("closing asks about unsaved work",box and not e.over(.3))
    if box: u.PostMessageW(box,0x111,2,0) # Cancel
    check("cancel keeps the editor open",until(lambda: not e.find("#32770")) and not e.over(.3))
    e.post(0x100,0x1B); e.post(0x100,0x56) # Esc, V: Select
    _,cc=e.rects(); undo=(cc[2]-cc[0]-int((138+8+62+7+8+36+17)*sc),int(22*sc)); e.post(0x201,1,*undo); e.post(0x202,0,*undo); time.sleep(.2)
    e.press(HTCLOSE); box=until(lambda: e.find("#32770"),2)
    if box: u.PostMessageW(box,0x111,7,0) # No: do not save
    check("then it closes",e.over(8)); check("the original is unchanged",open(pic,"rb").read()==before)
    e=Editor("--file",pic); e.drop(pic2); check("an untouched picture is replaced unasked",until(lambda: e.title().startswith("second.png")) and not e.find("#32770"),e.title())
    _,c=e.rects(); cx,cy=(c[2]-c[0])//2,(c[3]-c[1])//2-int(40*sc); e.arrow(cx,cy); until(lambda: e.title().startswith("• "))
    e.drop(pic); box=until(lambda: e.find("#32770"))
    if box: u.PostMessageW(box,0x111,7,0) # No
    check("No shows the dropped picture",box and until(lambda: e.title().startswith("invented.png")),e.title()); e.press(HTCLOSE); check("which has nothing to save",e.over(8))
    e=Editor(); check("without a picture: opens, and closes unasked",e.title()=="Stillpoint Editor",e.title()); e.press(HTCLOSE); check("closed",e.over(8))
    if len(sys.argv)>3:
        clip=os.path.join(OUT,"recording.mp4"); shutil.copyfile(sys.argv[3],clip); before=open(clip,"rb").read()
        e=Editor("--file",clip); print(f"      a recording is there after {e.took*1000:.0f} ms"); check("a recording opens",e.title()=="recording.mp4 — Stillpoint Editor",e.title())
        time.sleep(2.5); t=e.cpu(); time.sleep(2); used=e.cpu()-t; check("idle beside a recording: no work",used<.05,used)
        space=lambda: (e.post(0x100,0x20),e.post(0x101,0x20))
        t=e.cpu(); space(); time.sleep(3); used=e.cpu()-t; check("it plays",used>.05,used); print(f"      playing: {used/3*100:.0f}% of one processor core")
        space(); time.sleep(.5); t=e.cpu(); time.sleep(1.5); used=e.cpu()-t; check("Space stops it",used<.05,used)
        space(); time.sleep(7.5); t=e.cpu(); time.sleep(1.5); used=e.cpu()-t; check("at the end it stops by itself",used<.05,used)
        _,c=e.rects(); sc=u.GetDpiForWindow(e.h)/96; w,y=c[2]-c[0],c[3]-c[1]-int(35*sc)
        e.post(0x201,1,w//2,y); [e.post(0x200,1,w//2+d*w//100,y) for d in range(1,11)]; e.post(0x202,0,w//2+w//10,y); e.post(0x100,0x2E) # Delete
        check("a stretch is cut out",until(lambda: e.title().startswith("• ")),e.title())
        e.press(HTCLOSE); box=until(lambda: e.find("#32770")); check("closing asks about the cut",box)
        if box: u.PostMessageW(box,0x111,6,0) # Yes: save
        named=until(lambda: (b:=e.find("#32770")) and b!=box and u.IsWindowVisible(b) and b,10); time.sleep(1); check("and for a name",named)
        if named: u.PostMessageW(named,0x111,1,0) # Save
        check("it saves and closes by itself",e.over(30)); new=os.path.join(OUT,"recording-edited.mp4")
        check("the new file is there, the original unchanged, nothing else",os.path.exists(new) and open(clip,"rb").read()==before and sorted(f for f in os.listdir(OUT) if f.endswith(".mp4"))==["recording-edited.mp4","recording.mp4"],os.listdir(OUT))
finally:
    if e and not e.over(0): e.kill()
print(f"{sum(results)} of {len(results)} passed"); sys.exit(not all(results))
