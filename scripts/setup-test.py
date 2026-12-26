"""Installing, updating, going back, and removing from inside the program, with real programs.

    python scripts/setup-test.py <portable zip> <older setup folder> <new setup folder> <output folder> [settings|scripts]

Everything is below a new temporary folder and HKCU\\Software\\StillpointIsolated, and all windows
are on a hidden desktop of this test. All shortcuts are off, no key is sent, nothing is captured.
The running Stillpoint is not touched. Pictures of Settings go to the output folder.
"""
import ctypes as C, ctypes.wintypes as W, hashlib, json, os, shutil, subprocess as sp, sys, tempfile, time, zipfile, zlib, struct
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True); g=C.WinDLL("gdi32")
u.CreateDesktopW.restype=W.HANDLE; u.CreateDesktopW.argtypes=[W.LPCWSTR,C.c_void_p,C.c_void_p,W.DWORD,W.DWORD,C.c_void_p]; u.SetThreadDesktop.argtypes=[W.HANDLE]
u.PostMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]; u.GetWindowThreadProcessId.argtypes=[W.HWND,C.c_void_p]; u.GetClassNameW.argtypes=[W.HWND,W.LPWSTR,C.c_int]; u.GetWindowTextW.argtypes=[W.HWND,W.LPWSTR,C.c_int]
u.GetClientRect.argtypes=[W.HWND,C.c_void_p]; u.PrintWindow.argtypes=[W.HWND,W.HDC,W.UINT]; u.GetDC.restype=W.HDC; u.IsWindowVisible.argtypes=[W.HWND]
g.CreateCompatibleDC.restype=W.HDC; g.CreateCompatibleDC.argtypes=[W.HDC]; g.CreateCompatibleBitmap.restype=W.HANDLE; g.CreateCompatibleBitmap.argtypes=[W.HDC,C.c_int,C.c_int]
g.SelectObject.argtypes=[W.HDC,W.HANDLE]; g.GetDIBits.argtypes=[W.HDC,W.HANDLE,W.UINT,W.UINT,C.c_void_p,C.c_void_p,W.UINT]; g.DeleteDC.argtypes=[W.HDC]; g.DeleteObject.argtypes=[W.HANDLE]
k.OpenProcess.restype=W.HANDLE; k.QueryFullProcessImageNameW.argtypes=[W.HANDLE,W.DWORD,W.LPWSTR,C.c_void_p]; k.TerminateProcess.argtypes=[W.HANDLE,W.UINT]
u.SetProcessDpiAwarenessContext(C.c_void_p(-4))
NAME="StillpointSetupTest%d"%os.getpid(); DESK=u.CreateDesktopW(NAME,None,None,0,0x10000000,None)
assert DESK and u.SetThreadDesktop(DESK),C.get_last_error()
k.SetErrorMode(3)
ZIP,OLD,NEW,OUT=[os.path.abspath(a) for a in sys.argv[1:5]]; os.makedirs(OUT,exist_ok=True)
SCRIPTS=os.path.dirname(os.path.abspath(__file__)); TOP=tempfile.mkdtemp(prefix="stillpoint-setup-")
REAL=dict(os.environ)
class SI(C.Structure):
    _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",C.c_void_p),("i",W.HANDLE),("o",W.HANDLE),("e",W.HANDLE)]
class PI(C.Structure): _fields_=[("p",W.HANDLE),("t",W.HANDLE),("pid",W.DWORD),("tid",W.DWORD)]
results=[]
def check(name,ok,detail=""): results.append(bool(ok)); print(("ok    " if ok else "FAIL  ")+name+(f"   {detail}" if detail!="" and not ok else ""),flush=True)
def until(f,secs=15):
    end=time.time()+secs
    while time.time()<end:
        if f(): return True
        time.sleep(.05)
    return bool(f())
def start(*args):
    """A program on the desktop of this test, with the folders of the current case."""
    si=SI(cb=C.sizeof(SI),desk=NAME); pi=PI()
    assert k.CreateProcessW(None,C.create_unicode_buffer(sp.list2cmdline(args)),None,None,False,0x08000000,None,None,C.byref(si),C.byref(pi)),C.get_last_error()
    return pi
def run(*args,secs=40):
    pi=start(*args); done=k.WaitForSingleObject(W.HANDLE(pi.p),secs*1000)==0; code=W.DWORD(); k.GetExitCodeProcess(W.HANDLE(pi.p),C.byref(code)); return code.value if done else "still running"
def install(*args):
    """--install and its answer."""
    p,cmd=os.path.join(ROOT,"answer.txt"),os.path.join(ROOT,"install.cmd"); open(cmd,"w").write("@"+sp.list2cmdline([EXE,"--install",*args])+f' > "{p}"\n')
    code=run(os.path.join(os.environ["SystemRoot"],"System32","cmd.exe"),"/d","/c",cmd); return code,open(p,encoding="utf-8",errors="replace").read()
def path_of(pid):
    h=k.OpenProcess(0x1000,False,pid)
    if not h: return ""
    b=C.create_unicode_buffer(1024); n=W.DWORD(1024); ok=k.QueryFullProcessImageNameW(h,0,b,C.byref(n)); k.CloseHandle(W.HANDLE(h)); return b.value if ok else ""
def windows():
    """(window, class, process, program) of everything on the desktop of this test."""
    out=[]
    @C.WINFUNCTYPE(W.BOOL,W.HWND,W.LPARAM)
    def each(h,_):
        p=W.DWORD(); c=C.create_unicode_buffer(200); u.GetWindowThreadProcessId(h,C.byref(p)); u.GetClassNameW(h,c,200); out.append((h,c.value,p.value,path_of(p.value))); return True
    u.EnumDesktopWindows(W.HANDLE(DESK),each,0); return out
def tray(): return next(((h,p,x) for h,c,p,x in windows() if c.startswith("StillpointTrayHostClass")),None)
def tray_is(folder): t=tray(); return bool(t and os.path.dirname(t[2]).lower()==folder.lower())
def settings(folder):
    for h,c,p,x in windows():
        r=W.RECT(); u.GetClientRect(h,C.byref(r))
        if x.lower()==os.path.join(folder,"stillpoint-settings.exe").lower() and u.IsWindowVisible(h) and r.right>300: return h
def picture(h):
    r=W.RECT(); u.GetClientRect(h,C.byref(r)); w,hh=r.right,r.bottom; dc=u.GetDC(None); m=g.CreateCompatibleDC(dc); b=g.CreateCompatibleBitmap(dc,w,hh); g.SelectObject(m,b); u.PrintWindow(h,m,3)
    bi=(C.c_byte*64)(); C.memmove(bi,(C.c_int32*3)(40,w,-hh),12); C.memmove(C.addressof(bi)+12,(C.c_int16*2)(1,32),4)
    buf=C.create_string_buffer(w*hh*4); g.GetDIBits(m,b,0,hh,buf,bi,0); g.DeleteDC(m); g.DeleteObject(b); u.ReleaseDC(None,W.HDC(dc)); return w,hh,buf.raw
def save(p,name):
    w,h,raw=p; rows=bytearray()
    for y in range(h):
        line=raw[y*w*4:(y+1)*w*4]; rgb=bytearray(w*3); rgb[0::3]=line[2::4]; rgb[1::3]=line[1::4]; rgb[2::3]=line[0::4]; rows+=b"\0"+rgb
    part=lambda t,d: struct.pack(">I",len(d))+t+d+struct.pack(">I",zlib.crc32(t+d))
    open(os.path.join(OUT,name+".png"),"wb").write(b"\x89PNG\r\n\x1a\n"+part(b"IHDR",struct.pack(">IIBBBBB",w,h,8,2,0,0,0))+part(b"IDAT",zlib.compress(bytes(rows),6))+part(b"IEND",b""))
def click(h,x,y):
    for msg,wp in ((0x200,0),(0x201,1),(0x202,0)): u.PostMessageW(h,msg,wp,int(y)<<16|int(x)); time.sleep(.05)
def solid_button(h):
    """The light button in the dark theme that lies above the row with Save & Apply."""
    w,hh,raw=picture(h); s=u.GetDpiForWindow(W.HWND(h))/96; want=bytes((0xf4,0xf3,0xf3)); found=[]
    for y in range(int(40*s),int(hh-60*s),4):
        line=raw[y*w*4:(y+1)*w*4]; xs=[x for x in range(int(200*s),w,3) if line[x*4:x*4+3]==want]
        if len(xs)*3>40*s and xs[-1]-xs[0]<260*s: found.append((y,sum(xs)/len(xs)))
    return found[len(found)//2][::-1] if found else None
def tree(d): return {os.path.relpath(os.path.join(r,f),d):hashlib.sha256(open(os.path.join(r,f),"rb").read()).hexdigest() for r,_,fs in os.walk(d) for f in fs}
def script(name,*args):
    # The scripts of 0.10.0 and earlier ask a running copy to quit on the user's desktop, where that
    # reaches the Stillpoint in use. So no copy of the test may run when a script changes something.
    if os.path.basename(name)!="status.ps1":
        [k.TerminateProcess(k.OpenProcess(1,False,p),0) for _,c,p,x in windows() if x.lower().startswith(TOP.lower())]; assert until(lambda: not tray())
    return sp.run(["pwsh","-NoProfile","-NonInteractive","-File",name,*args],capture_output=True,text=True,env=REAL)
def case(name):
    global ROOT,LOCAL,APPDIR,DATA,PORTABLE,EXE
    ROOT=os.path.join(TOP,name); LOCAL=os.path.join(ROOT,"Local"); APPDIR=os.path.join(LOCAL,"Programs","Stillpoint"); DATA=os.path.join(LOCAL,"Stillpoint"); temp=os.path.join(ROOT,"Temp"); os.makedirs(temp)
    for n,v in dict(STILLPOINT_TEST_ISOLATED_ROOT=ROOT,STILLPOINT_TEST_HIDDEN_DESKTOP=NAME,STILLPOINT_TEST_SYNTHETIC_DESKTOP="1",LOCALAPPDATA=LOCAL,APPDATA=os.path.join(ROOT,"Roaming"),TEMP=temp,TMP=temp).items(): os.environ[n]=v
    zipfile.ZipFile(ZIP).extractall(ROOT); PORTABLE=os.path.join(ROOT,"Stillpoint"); EXE=os.path.join(PORTABLE,"stillpoint.exe"); d=os.path.join(PORTABLE,"data"); os.makedirs(os.path.join(d,"captures"))
    open(os.path.join(d,"config.toml"),"w").write('theme = "dark"\n'+"".join(f'{n} = ""\n' for n in ("quick_capture_hotkey","annotate_capture_hotkey","active_window_hotkey","repeat_region_hotkey","record_hotkey","repeat_recording_hotkey","scrolling_hotkey")))
    open(os.path.join(d,"captures","one.png"),"wb").write(b"a capture"); open(os.path.join(d,"captures","two.mp4"),"wb").write(b"a recording"); print("\n"+name)
def status(): r=script(os.path.join(SCRIPTS,"status.ps1"),"-IsolatedRoot",ROOT); return r.returncode,r.stdout
def installed(): p=os.path.join(APPDIR,"install-manifest.json"); return json.load(open(p,encoding="utf-8-sig"))["product_version"] if os.path.exists(p) else None
def captures(): return all(os.path.exists(os.path.join(DATA,"captures",f)) for f in ("one.png","two.mp4"))
def release(d): return json.load(open(os.path.join(d,"release-manifest.json"),encoding="utf-8-sig"))["product_version"]
def in_use():
    """Running Stillpoint programs that do not belong to this test. A worker ends by itself when idle."""
    out=sp.run(["pwsh","-NoProfile","-Command","Get-Process stillpoint,stillpoint-settings -ErrorAction SilentlyContinue | Where-Object CommandLine -notlike '* --worker*' | ForEach-Object { \"$($_.Id)|$($_.Path)\" }"],capture_output=True,text=True,env=REAL).stdout
    return {l for l in out.splitlines() if "\\stillpoint-setup-" not in l.lower()}
USED=in_use()
PART=sys.argv[5] if len(sys.argv)>5 else ""
def from_settings():
    case("From Settings")
    start(EXE); check("the portable copy runs",until(lambda: tray_is(PORTABLE)))
    start(os.path.join(PORTABLE,"stillpoint-settings.exe")); until(lambda: settings(PORTABLE)); h=settings(PORTABLE); time.sleep(1); save(picture(h),"1-portable")
    before={n:v for n,v in tree(PORTABLE).items() if "runtime_status" not in n and "lifecycle" not in n}
    b=solid_button(h); check("Settings offers to install",b); click(h,*b)
    check("the installed copy takes over from the portable one",until(lambda: tray_is(APPDIR),30),tray())
    time.sleep(1.5); save(picture(h),"2-installed"); code,text=status(); check("status.ps1 finds everything in order",code==0,text)
    check("settings and captures are copied",captures() and "theme" in open(os.path.join(DATA,"config.toml")).read())
    after={n:v for n,v in tree(PORTABLE).items() if "runtime_status" not in n and "lifecycle" not in n}; check("the portable copy is unchanged",before==after,set(before.items())^set(after.items()))
    check("the installation is not portable",not os.path.exists(os.path.join(APPDIR,"portable.txt")))
    b=solid_button(h); check("Settings leads to the installed Settings",b); click(h,*b); check("they open, and the others close",until(lambda: settings(APPDIR) and not settings(PORTABLE)))
    h=settings(APPDIR); time.sleep(1); s=u.GetDpiForWindow(W.HWND(h))/96; [u.PostMessageW(h,0x20A,(-120&0xffff)<<16,int(300*s)<<16|int(400*s)) for _ in range(12)]; time.sleep(.7); save(picture(h),"3-installed-settings")

    pic=os.path.join(ROOT,"invented.png"); save((900,600,bytes((120,90,60,255))*540000),pic[:-4])
    editor=start(os.path.join(APPDIR,"stillpoint.exe"),"--editor","--file",pic); find=lambda: next((h for h,c,p,x in windows() if p==editor.pid and "Editor" in c),None)
    check("an editor of the installation opens",until(find)); APP=os.path.join(APPDIR,"stillpoint.exe"); everything=tree(APPDIR)
    check("nothing is removed while an editor is open",run(APP,"--uninstall","--quiet")==5 and tree(APPDIR)==everything and tray_is(APPDIR))
    e=find(); r=W.RECT(); u.GetClientRect(e,C.byref(r)); x,y=r.right//2-80,r.bottom//2-100; post=lambda m,w,d: u.PostMessageW(e,m,w,(y+d)<<16|(x+2*d))
    post(0x201,1,0); [post(0x200,1,d) for d in range(0,81,8)]; post(0x202,0,80); title=lambda: (lambda b: (u.GetWindowTextW(e,b,100),b.value)[1])(C.create_unicode_buffer(100))
    check("a drawn arrow is an unsaved edit",until(lambda: title().startswith("\u2022 "),5),title()); mark=install(); check("nothing is updated with unsaved edits",mark[0]==5 and tree(APPDIR)==everything,mark)
    u.PostMessageW(find(),0x10,0,0); k.WaitForSingleObject(W.HANDLE(editor.p),5000); k.TerminateProcess(W.HANDLE(editor.p),0)
    check("restarting gives a new tray program",(lambda old: run(APP,"--restart")==0 and tray_is(APPDIR) and tray()[1]!=old)(tray()[1]))
    code=run(APP,"--uninstall","--quiet"); check("removing works while Settings is open",code==0,(code,[(c,os.path.basename(x)) for _,c,p,x in windows() if x.lower().startswith(APPDIR.lower())]))
    check("nothing of it runs any more",until(lambda: not tray() and not settings(APPDIR)),tray())
    check("the program and its folder are gone",not os.path.exists(APPDIR) and not os.path.exists(os.path.join(ROOT,"StartMenu","Stillpoint")),os.path.exists(APPDIR) and tree(APPDIR))
    check("captures and settings are still there",captures() and os.path.exists(os.path.join(DATA,"config.toml")))
    check("status.ps1 says that nothing is installed",status()[0]==1)
    print("      left in the folder for temporary files:",[f for f in os.listdir(os.environ["TEMP"])] or "nothing")

def with_scripts():
    case("Together with the scripts")
    old,new=release(OLD),release(NEW); inst=lambda d: script(os.path.join(d,"tools","install.ps1"),"-IsolatedRoot",ROOT)
    r=inst(OLD); check(f"install.ps1 installs {old}",r.returncode==0 and installed()==old,r.stdout)
    a=install(); check("the program updates it",a[0]==0 and installed()==new,(a,installed())); code,text=status(); check("status.ps1 finds everything in order",code==0,text)
    r=script(os.path.join(APPDIR,"tools","rollback.ps1"),"-IsolatedRoot",ROOT); check("rollback.ps1 goes back",r.returncode==0 and installed()==old,r.stdout); check("still in order",status()[0]==0)
    a=install(); check("the program updates it again",a[0]==0 and installed()==new and status()[0]==0,a)
    until(lambda: tray_is(APPDIR)); [k.TerminateProcess(k.OpenProcess(1,False,p),0) for _,c,p,x in windows() if x.lower().startswith(APPDIR.lower())]; until(lambda: not tray())
    code=run(os.path.join(APPDIR,"stillpoint.exe"),"--rollback","--quiet"); check("the program goes back by itself",installed()==old and status()[0]==0,(code,installed(),status()[1])); check("and starts the earlier version",tray_is(APPDIR),code)
    [k.TerminateProcess(k.OpenProcess(1,False,p),0) for _,c,p,x in windows() if x.lower().startswith(APPDIR.lower())]; until(lambda: not tray())
    r=script(os.path.join(SCRIPTS,"uninstall.ps1"),"-IsolatedRoot",ROOT); check("uninstall.ps1 removes it",r.returncode==0 and not os.path.exists(APPDIR),r.stdout)
    a=install("--startup","on"); check("the program installs without the scripts",a[0]==0 and status()[0]==0,a)
    [k.TerminateProcess(k.OpenProcess(1,False,p),0) for _,c,p,x in windows() if x.lower().startswith(APPDIR.lower())]; until(lambda: not tray())
    r=inst(NEW); check("install.ps1 takes over",r.returncode==0 and "WINDOWS STARTUP: on" in r.stdout and status()[0]==0,r.stdout); r=script(os.path.join(SCRIPTS,"uninstall.ps1"),"-IsolatedRoot",ROOT); check("and removes it",r.returncode==0 and not os.path.exists(APPDIR),r.stdout)
try:
    if PART!="scripts": from_settings()
    if PART!="settings": with_scripts()
finally:
    for _,c,p,x in windows():
        if x.lower().startswith(TOP.lower()): k.TerminateProcess(k.OpenProcess(1,False,p),0)
    for n in ("From Settings","Together with the scripts"):
        key=hashlib.sha256(os.path.join(TOP,n).lower().encode()).hexdigest()[:16].upper(); sp.run(["reg","delete",r"HKCU\Software\StillpointIsolated"+"\\"+key,"/f"],capture_output=True)
    check("programs that were running before still run",USED<=in_use(),USED-in_use())
    time.sleep(1); shutil.rmtree(TOP,ignore_errors=True)
print(f"\n{sum(results)} of {len(results)} passed"); sys.exit(0 if results and all(results) else 1)
