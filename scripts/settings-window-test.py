"""Opens every page of Settings on a separate, invisible desktop and saves a picture of each.

Usage: settings-window-test.py <folder with stillpoint-settings.exe, a test build> <output folder>

Nothing is saved: the window gets its own settings file and "Save & Apply" is never pressed.
Checks that every page opens and differs, in dark and light, and that the pages of 0.6.0 are all
still there. Whether they look right is seen in the pictures.
"""
import ctypes as C, ctypes.wintypes as W, os, subprocess as sp, sys, time, zlib, struct
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True); g=C.WinDLL("gdi32")
u.CreateDesktopW.restype=W.HANDLE; u.CreateDesktopW.argtypes=[W.LPCWSTR,C.c_void_p,C.c_void_p,W.DWORD,W.DWORD,C.c_void_p]; u.SetThreadDesktop.argtypes=[W.HANDLE]
u.FindWindowW.restype=W.HWND; u.FindWindowW.argtypes=[W.LPCWSTR,W.LPCWSTR]; u.PostMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]
u.GetClientRect.argtypes=[W.HWND,C.c_void_p]; u.PrintWindow.argtypes=[W.HWND,W.HDC,W.UINT]; u.GetDC.restype=W.HDC; u.GetDpiForWindow.argtypes=[W.HWND]; u.IsWindowVisible.argtypes=[W.HWND]
g.CreateCompatibleDC.restype=W.HDC; g.CreateCompatibleDC.argtypes=[W.HDC]; g.CreateCompatibleBitmap.restype=W.HANDLE; g.CreateCompatibleBitmap.argtypes=[W.HDC,C.c_int,C.c_int]
g.SelectObject.argtypes=[W.HDC,W.HANDLE]; g.GetDIBits.argtypes=[W.HDC,W.HANDLE,W.UINT,W.UINT,C.c_void_p,C.c_void_p,W.UINT]
u.SetProcessDpiAwarenessContext(C.c_void_p(-4))
NAME="StillpointSettingsTest%d"%os.getpid(); DESK=u.CreateDesktopW(NAME,None,None,0,0x10000000,None); assert DESK and u.SetThreadDesktop(DESK),C.get_last_error()
class SI(C.Structure):
    _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",C.c_void_p),("i",W.HANDLE),("o",W.HANDLE),("e",W.HANDLE)]
class PI(C.Structure): _fields_=[("p",W.HANDLE),("t",W.HANDLE),("pid",W.DWORD),("tid",W.DWORD)]
APP,OUT=[os.path.abspath(a) for a in sys.argv[1:3]]; os.makedirs(OUT,exist_ok=True); EXE=os.path.join(APP,"stillpoint-settings.exe")
version=sp.run([EXE,"--version"],capture_output=True,text=True).stdout.strip()
ENUM=C.WINFUNCTYPE(W.BOOL,W.HWND,W.LPARAM); u.EnumDesktopWindows.argtypes=[W.HANDLE,ENUM,W.LPARAM]; u.GetWindowThreadProcessId.argtypes=[W.HWND,C.c_void_p]; u.GetWindow.argtypes=[W.HWND,W.UINT]; u.GetWindow.restype=W.HWND
def window_of(pid):
    """The title of a test build differs, so the window is found by its process."""
    out=[]
    def f(h,_):
        p=W.DWORD(); u.GetWindowThreadProcessId(h,C.byref(p)); r=W.RECT(); u.GetClientRect(h,C.byref(r))
        if p.value==pid and u.IsWindowVisible(h) and r.right>300: out.append(h)
        return True
    u.EnumDesktopWindows(DESK,ENUM(f),0); return out[0] if out else None
def picture(h):
    r=W.RECT(); u.GetClientRect(h,C.byref(r)); w,hh=r.right,r.bottom; dc=u.GetDC(None); m=g.CreateCompatibleDC(dc); b=g.CreateCompatibleBitmap(dc,w,hh); g.SelectObject(m,b); u.PrintWindow(h,m,3)
    bi=(C.c_byte*64)(); C.memmove(bi,(C.c_int32*3)(40,w,-hh),12); C.memmove(C.addressof(bi)+12,(C.c_int16*2)(1,32),4)
    buf=C.create_string_buffer(w*hh*4); g.GetDIBits(m,b,0,hh,buf,bi,0); return w,hh,buf.raw
def save(p,path):
    w,h,raw=p; rows=bytearray()
    for y in range(h):
        line=raw[y*w*4:(y+1)*w*4]; rgb=bytearray(w*3); rgb[0::3]=line[2::4]; rgb[1::3]=line[1::4]; rgb[2::3]=line[0::4]; rows+=b"\0"+rgb
    part=lambda t,d: struct.pack(">I",len(d))+t+d+struct.pack(">I",zlib.crc32(t+d))
    open(path,"wb").write(b"\x89PNG\r\n\x1a\n"+part(b"IHDR",struct.pack(">IIBBBBB",w,h,8,2,0,0,0))+part(b"IDAT",zlib.compress(bytes(rows),6))+part(b"IEND",b""))
ok=[]
def check(name,good,detail=""): ok.append(bool(good)); print(("ok    " if good else "FAIL  ")+name+(f"   {detail}" if detail!="" else ""),flush=True)
print("     ",version)
# Rows of the navigation, in units of 1/96 inch: 36 high, 4 apart, a line after the fifth.
PAGES=dict(general=0,capture=1,recording=2,hotkeys=3,output=4,advanced=5,about=6)
for theme in ("dark","light"):
    cfg=os.path.join(OUT,f"config-{theme}.toml"); open(cfg,"w").write(f'theme = "{theme}"\n'); before=open(cfg,"rb").read()
    si=SI(cb=C.sizeof(SI),desk=NAME); pi=PI(); t=time.time()
    assert k.CreateProcessW(None,C.create_unicode_buffer(sp.list2cmdline([EXE,"--config",cfg])),None,None,False,0x08000000,None,None,C.byref(si),C.byref(pi)),C.get_last_error()
    try:
        h=None
        while not h and time.time()-t<15: h=window_of(pi.pid); time.sleep(.05)
        check(f"{theme}: the window opens",h,f"{(time.time()-t)*1000:.0f} ms"); time.sleep(1)
        if not h: continue
        s=u.GetDpiForWindow(h)/96; seen=[]
        for page,i in PAGES.items():
            y=int((14+26+16+18+i*40+(5 if i>4 else 0))*s); at=y<<16|int(80*s)
            for msg,wp in ((0x200,0),(0x201,1),(0x202,0)): u.PostMessageW(h,msg,wp,at); time.sleep(.05)
            u.PostMessageW(h,0x200,0,int(300*s)<<16|int(191*s)); time.sleep(.45); p=picture(h); save(p,os.path.join(OUT,f"{page}-{theme}.png"))
            check(f"{theme}: {page}",p[2] not in seen and len(set(p[2][::4003]))>4,f"{p[0]} x {p[1]}"); seen.append(p[2])
            if page=="recording":  # The lower half, with the switches for sound.
                for _ in range(12): u.PostMessageW(h,0x20A,(-120&0xffff)<<16,int(300*s)<<16|int(300*s)); time.sleep(.03)
                time.sleep(.6); q=picture(h); save(q,os.path.join(OUT,f"recording-lower-{theme}.png")); check(f"{theme}: recording, scrolled down",q[2]!=p[2]); seen.append(q[2])
        check(f"{theme}: the settings file is unchanged",open(cfg,"rb").read()==before)
    finally: k.TerminateProcess(W.HANDLE(pi.p),0)
print(sum(ok),"of",len(ok),"passed"); sys.exit(0 if all(ok) else 1)
